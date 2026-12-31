//! Renderer-independent pagination for normalized reading IR.
#[cfg(test)]
mod reader_regressions;
#[cfg(test)]
mod ruby_tests;

#[cfg(test)]
mod deferred_tests;
pub mod image_processing;
pub mod linebreak;
pub mod text_layout;
mod drop_caps;
mod authored_floats;
pub mod timing;
use text_layout::{Layout, PositionedLayoutItem};

mod caption_labels;
#[cfg(test)]
mod figure_typesetting_tests;
mod formula_images;
pub mod formula_notes;
mod formula_raster;
pub use rebook_math::math::MathResult;
mod headings;
mod hyphen_cache;
#[cfg(test)]
mod image_sizing_tests;
mod image_text;
mod list_markers;
#[cfg(test)]
mod list_geometry_tests;
mod media_captions;
mod note_spacing;
mod raster_cache;
mod semantic_lists;
mod semantic_paragraphs;
mod table_alignment;
mod table_captions;
mod text_figures;
pub use table_captions::{Presentation as TablePresentation, presentation as table_presentation};
mod table_shaping;
mod table_widths;
pub use table_widths::TableWidthStats;
mod web_links;
pub use raster_cache::{
    DeferredRaster, RasterCacheStats, RasterOrigin, clear_raster_cache, load_original_raster,
    raster_cache_stats, retire_publication_rasters,
};
pub use semantic_lists::semantic_list_groups;
pub use semantic_paragraphs::{
    DEFAULT_FOCUS_GROUP_LINE_LIMIT, FocusGroupScope, count_distinct_visual_lines, focus_group_scopes,
    semantic_paragraph_groups, should_split_focus_list,
};

/// Avoid copying blocks without footnotes, especially image-heavy chapters.
pub fn numbered_semantic_footnotes(block: &Block) -> Cow<'_, Block> {
    fn has_notes(block: &Block) -> bool {
        let has = |t: &TextBlock| !paragraph_footnotes(t).is_empty();
        match block {
            Block::Text(t) => has(t),
            Block::Quote(q) => q.body.iter().chain(q.attribution.iter()).any(has),
            Block::Table(t) => t.text_blocks().any(has),
            Block::Figure(f) => f.text_blocks().any(has),
            Block::Note(n) => n.blocks.iter().any(has_notes),
            _ => false,
        }
    }
    if !has_notes(block) {
        return Cow::Borrowed(block);
    }
    let mut result = block.clone();
    number_semantic_footnotes(&mut result);
    Cow::Owned(result)
}

/// Shared display numbering for a complete semantic block, before pagination.
pub fn number_semantic_footnotes(block: &mut Block) {
    number_semantic_footnotes_from(block, &mut ReferenceNumbers::default());
}

#[derive(Clone, Copy, Default)]
struct ReferenceNumbers {
    footnote: u32,
    citation: u32,
    number_citations: bool,
}

fn number_semantic_footnotes_from(block: &mut Block, next: &mut ReferenceNumbers) {
    fn text(block: &mut TextBlock, next: &mut ReferenceNumbers) {
        for range in paragraph_footnotes(block) {
            next.footnote += 1;
            for inline in &mut block.content[range] {
                if let Inline::Text(run) = inline {
                    run.style.footnote_number = next.footnote;
                }
            }
        }
        if !next.number_citations { return; }
        let mut previous = 0;
        for inline in &mut block.content {
            if let Inline::Text(run) = inline {
                let id = run.style.inline_citation;
                if id != 0 {
                    if id != previous { next.citation += 1; }
                    run.style.citation_number = next.citation;
                }
                previous = id;
            } else {
                previous = 0;
            }
        }
    }
    fn visit(block: &mut Block, next: &mut ReferenceNumbers) {
        match block {
            Block::Text(t) => text(t, next),
            Block::Quote(q) => {
                for t in q.body.iter_mut().chain(q.attribution.iter_mut()) {
                    text(t, next);
                }
            }
            Block::Table(t) => {
                for p in &mut t.before {
                    text(p, next);
                }
                for row in &mut t.rows {
                    for cell in &mut row.cells {
                        text(&mut cell.text, next);
                    }
                }
                for p in &mut t.after {
                    text(p, next);
                }
            }
            Block::Figure(f) => {
                for p in f.text_blocks_mut() {
                    text(p, next);
                }
            }
            Block::Note(n) => {
                for b in &mut n.blocks {
                    visit(b, next);
                }
            }
            _ => {}
        }
    }
    visit(block, next);
}

/// List items share footnote and citation display scopes; ordinary paragraphs restart.
pub fn number_list_footnotes(blocks: &mut [Block]) {
    let refs: Vec<_> = blocks.iter().collect();
    let groups = semantic_list_groups(&refs);
    for group in groups {
        let mut next = ReferenceNumbers { number_citations: true, ..Default::default() };
        let mut previous_start = next;
        for block in &mut blocks[group] {
            if matches!(block, Block::Text(t) if t.source.is_none()) {
                number_semantic_footnotes_from(block, &mut previous_start.clone());
            } else {
                previous_start = next;
                number_semantic_footnotes_from(block, &mut next);
            }
        }
    }
}

/// Consecutive styled runs belonging to each footnote, in paragraph order.
pub fn paragraph_footnotes(block: &TextBlock) -> Vec<Range<usize>> {
    let is_note = |run: &TextRun| {
        run.style.inline_citation == 0
            && (run.style.inline_role == InlineRole::Footnote
                || (run
                    .link
                    .as_ref()
                    .is_some_and(|link| link.fragment().is_some())
                    && (run.style.link_role == LinkRole::FootnoteReference
                        || (run.style.link_role == LinkRole::Normal
                            && run.style.baseline == TextBaseline::Superscript))))
    };
    let mut result = Vec::new();
    let mut index = 0;
    while index < block.content.len() {
        let Inline::Text(first) = &block.content[index] else {
            index += 1;
            continue;
        };
        if !is_note(first) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while let Some(Inline::Text(next)) = block.content.get(index) {
            if !is_note(next)
                || next.link != first.link
                || next.style.inline_role != first.style.inline_role
                || (first.link.is_some() && next.text == first.text)
            {
                break;
            }
            index += 1;
        }
        if block.content[start..index]
            .iter()
            .any(|inline| matches!(inline, Inline::Text(run) if !run.text.trim().is_empty()))
        {
            result.push(start..index);
        }
    }
    result
}

/// Whether a paragraph consists only of a recognized formula image or a
/// numbered image, rendered as one display row in unified mode.
pub fn is_display_formula(block: &rebook_publication::TextBlock) -> bool {
    formula_images::only_formula(block).is_some()
        || matches!(block.content.as_slice(),[Inline::Math(run)] if run.original.is_some() && run.display)
}

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use image::ImageError;
use parley::setting::Tag;
use parley::{
    Alignment, AlignmentOptions, FontContext, FontFamily, FontStyle, FontVariation, FontVariations,
    FontWeight, IndentOptions, InlineBox as ParleyInlineBox, InlineBoxKind, LayoutContext,
    LineHeight, StyleProperty,
};
use read_fonts::{FontRef, TableProvider as _};
use rebook_publication::{
    Block, BlockStyle, BookSource, CaptionPosition, FixedPageDimensions, FixedPageTextLayer,
    FixedPageTextRect, ImageBlock, ImageLength, ImageStyle, Inline, InlineImageAlignment,
    InlineRole, LinkRole, MathRun, NoteBlockKind, PublicationError, PublicationUrl,
    RenditionLayout, Rgba, Section, SeparatorKind, SourceRange, TableBlock, TableCell,
    TextAlignment, TextBaseline, TextBlock, TextBlockKind, TextRun, TextStyle, WritingSystem,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation as _;

#[cfg(test)]
thread_local! {
    static DISABLE_BREAK_PLAN_REUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const QUOTE_VERTICAL_PADDING: f32 = 12.0;
const QUOTE_MINIMUM_HORIZONTAL_PADDING: f32 = 16.0;
const LITERATA_FAMILY: &str = "Literata";
const LEGACY_YSABEAU_FAMILY: &str = "Ysabeau Office";
const OPTICAL_SIZE_TAG: Tag = Tag::new(b"opsz");
const MIN_OPTICAL_SIZE: f32 = 7.0;
const MAX_OPTICAL_SIZE: f32 = 72.0;
const CSS_PX_TO_POINTS: f32 = 0.75;

/// Shared light-theme accent used by semantic quote decorations and block activation fills.
pub const LIGHT_QUOTE_ACCENT_COLOR: Rgba = Rgba {
    red: 0xDC,
    green: 0xE2,
    blue: 0xE8,
    alpha: 255,
};

/// Dark-theme quote accent keeps light reader text legible on an active quote block.
pub const DARK_QUOTE_ACCENT_COLOR: Rgba = Rgba {
    red: 0x43,
    green: 0x48,
    blue: 0x4E,
    alpha: 255,
};

/// Returns the quote accent that matches the active reader theme.
#[must_use]
pub const fn quote_accent_color(dark: bool) -> Rgba {
    if dark {
        DARK_QUOTE_ACCENT_COLOR
    } else {
        LIGHT_QUOTE_ACCENT_COLOR
    }
}

fn quote_accent_for_foreground(foreground: Rgba) -> Rgba {
    // Reader foregrounds are dark on light pages and light on dark pages.
    // Integer Rec. 709 weights avoid float comparisons in this hot layout path.
    let luminance = u32::from(foreground.red) * 54
        + u32::from(foreground.green) * 183
        + u32::from(foreground.blue) * 19;
    quote_accent_color(luminance > 128 * 256)
}

const DEFAULT_COLUMN_GAP: f32 = 36.0;
const IMAGE_BLOCK_GAP: f32 = 14.0;
const TABLE_BLOCK_GAP: f32 = 14.0;
const MIN_COLUMN_WIDTH: f32 = 360.0;
const MAX_COLUMN_WIDTH: f32 = 800.0;
const DEFAULT_TOP_MARGIN: f32 = 0.0;
const DEFAULT_BOTTOM_MARGIN: f32 = 24.0;

/// Logical viewport in device-independent pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutViewport {
    pub width: u32,
    pub height: u32,
    /// Physical pixels per logical pixel, used only for raster quality.
    pub raster_scale: f32,
}

impl LayoutViewport {
    pub fn new(width: u32, height: u32) -> Result<Self, LayoutError> {
        if width == 0 || height == 0 {
            return Err(LayoutError::InvalidViewport);
        }
        Ok(Self {
            width,
            height,
            raster_scale: 1.0,
        })
    }

    pub fn with_raster_scale(mut self, scale: f32) -> Self {
        self.raster_scale = if scale.is_finite() {
            scale.clamp(1.0, 4.0)
        } else {
            1.0
        };
        self
    }
}

/// User-controlled values that invalidate pagination.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderStyle {
    pub typography: ReaderTypography,
    pub typesetting: ReaderTypesetting,
    /// Publication-wide writing system used by automatic typography defaults.
    pub writing_system: WritingSystem,
    pub horizontal_margin: f32,
    /// Shrink preferred margins to retain this text width when space permits.
    pub minimum_content_width: f32,
    /// Smallest side margin used with `minimum_content_width`.
    pub minimum_horizontal_margin: f32,
    pub top_margin: f32,
    pub bottom_margin: f32,
    pub column_gap: f32,
    /// Minimum visual gap between consecutive prose paragraphs. A zero value
    /// preserves the publication-authored margins exactly.
    pub minimum_paragraph_gap: f32,
    pub spread: SpreadMode,
    /// Replaces linked superscript markers with semantic footnote icon slots.
    pub focus_footnote_icons: bool,
    /// Use website icons while retaining authored text metrics (e.g. popups).
    pub website_icons: bool,
    pub foreground: Rgba,
    pub background: Rgba,
}

/// Chooses whether reflowable content follows publication-authored metrics or
/// the reader's semantic, cross-book typesetting profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TypesettingMode {
    #[default]
    Book,
    Unified,
}

/// Selects the paragraph breakpoint algorithm while retaining Parley for
/// shaping, line construction, alignment, and justification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LineBreakStrategy {
    #[default]
    Greedy,
    Optimized,
}

/// Chooses whether paragraph indentation follows the book language or an
/// explicit reader value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ParagraphIndentMode {
    #[default]
    Auto,
    Custom,
}

/// Platform presentation of semantic quotations; source semantics stay shared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuoteStyle { #[default] Accent, Filled }

/// Reader-controlled metrics applied consistently to semantic reading blocks.
/// Relative values scale with the base reading font so one font-size change
/// keeps headings, prose, and tables in proportion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderTypesetting {
    pub quote_style: QuoteStyle,
    /// Mobile standalone images fit the available reader/preview area.
    pub fit_block_images: bool,
    pub mode: TypesettingMode,
    pub line_break_strategy: LineBreakStrategy,
    pub heading_scale: f32,
    pub body_line_height: f32,
    pub paragraph_indent_mode: ParagraphIndentMode,
    pub paragraph_indent_em: f32,
    pub paragraph_gap_em: f32,
    pub heading_body_gap_em: f32,
    pub media_gap_em: f32,
    pub caption_font_scale: f32,
    pub caption_gap_em: f32,
    pub list_indent_em: f32,
    pub table_font_scale: f32,
    pub table_line_height: f32,
    pub table_cell_padding_em: f32,
}

impl ReaderTypesetting {
    pub fn unified() -> Self {
        Self {
            mode: TypesettingMode::Unified,
            line_break_strategy: LineBreakStrategy::Optimized,
            ..Self::default()
        }
    }

    /// Repairs persisted values before they participate in layout cache keys.
    pub fn normalize(&mut self) {
        self.heading_scale = finite_clamp(self.heading_scale, 1.1, 2.2, 1.6);
        self.body_line_height = finite_clamp(self.body_line_height, 1.2, 2.4, 1.5);
        self.paragraph_indent_em = finite_clamp(self.paragraph_indent_em, 0.0, 4.0, 2.0);
        self.paragraph_gap_em = finite_clamp(self.paragraph_gap_em, 0.0, 2.0, 0.5);
        self.heading_body_gap_em = finite_clamp(self.heading_body_gap_em, 0.2, 2.0, 0.7);
        self.media_gap_em = finite_clamp(self.media_gap_em, 0.5, 2.0, 1.0);
        self.caption_font_scale = finite_clamp(self.caption_font_scale, 0.7, 1.0, 0.88);
        self.caption_gap_em = finite_clamp(self.caption_gap_em, 0.2, 1.0, 0.35);
        self.list_indent_em = finite_clamp(self.list_indent_em, 0.5, 3.0, 1.5);
        self.table_font_scale = finite_clamp(self.table_font_scale, 0.7, 1.2, 0.9);
        self.table_line_height = finite_clamp(self.table_line_height, 1.1, 2.0, 1.45);
        self.table_cell_padding_em = finite_clamp(self.table_cell_padding_em, 0.2, 1.0, 0.35);
    }
}

impl Default for ReaderTypesetting {
    fn default() -> Self {
        Self {
            quote_style: QuoteStyle::Accent,
            fit_block_images: false,
            mode: TypesettingMode::Book,
            line_break_strategy: LineBreakStrategy::Greedy,
            heading_scale: 1.6,
            body_line_height: 1.5,
            paragraph_indent_mode: ParagraphIndentMode::Auto,
            paragraph_indent_em: 2.0,
            paragraph_gap_em: 0.5,
            heading_body_gap_em: 0.7,
            media_gap_em: 1.0,
            caption_font_scale: 0.88,
            caption_gap_em: 0.35,
            list_indent_em: 1.5,
            table_font_scale: 0.9,
            table_line_height: 1.45,
            table_cell_padding_em: 0.35,
        }
    }
}

/// Generic family used for ordinary reading text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReaderDefaultFont {
    #[default]
    Serif,
    SansSerif,
    Other,
}

/// One explicit Western font selection used by a language profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderFontChoice {
    pub category: ReaderDefaultFont,
    pub family: String,
}

/// Readest-compatible native typography preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderTypography {
    pub default_font: ReaderDefaultFont,
    pub default_cjk_font: String,
    pub serif_font: String,
    pub sans_serif_font: String,
    pub other_font: String,
    /// Western letters and digits used in CJK-primary books. `None` inherits
    /// the Latin profile's primary selection.
    pub cjk_default_font: Option<ReaderFontChoice>,
    /// CJK fallback used in Latin-primary books. `None` inherits the CJK
    /// profile's primary family.
    pub latin_cjk_font: Option<String>,
    pub monospace_font: String,
    pub font_size: f32,
    pub minimum_font_size: f32,
    pub font_weight: u16,
}

impl ReaderTypography {
    /// Repairs persisted or externally supplied settings before layout uses them.
    pub fn normalize(&mut self) {
        let defaults = Self::default();
        let configured_other = self.other_font.trim();
        let used_deprecated_primary = self.default_font == ReaderDefaultFont::Other
            && (configured_other.eq_ignore_ascii_case(LEGACY_YSABEAU_FAMILY)
                || configured_other.eq_ignore_ascii_case(LITERATA_FAMILY));
        if used_deprecated_primary {
            self.default_font = ReaderDefaultFont::Serif;
            self.serif_font = LITERATA_FAMILY.into();
            self.other_font.clear();
        }
        if let Some(choice) = &mut self.cjk_default_font
            && choice
                .family
                .trim()
                .eq_ignore_ascii_case(LEGACY_YSABEAU_FAMILY)
        {
            choice.category = ReaderDefaultFont::Serif;
            choice.family = LITERATA_FAMILY.into();
        } else if let Some(choice) = &mut self.cjk_default_font
            && choice.family.trim().eq_ignore_ascii_case(LITERATA_FAMILY)
        {
            choice.category = ReaderDefaultFont::Serif;
            choice.family = LITERATA_FAMILY.into();
        }
        normalize_family(&mut self.default_cjk_font, &defaults.default_cjk_font);
        if self.default_cjk_font.eq_ignore_ascii_case("LXGW WenKai") {
            self.default_cjk_font = "LXGW WenKai GB Screen".into();
        }
        normalize_family(&mut self.serif_font, &defaults.serif_font);
        normalize_family(&mut self.sans_serif_font, &defaults.sans_serif_font);
        self.other_font = self.other_font.trim().to_owned();
        if let Some(choice) = &mut self.cjk_default_font {
            choice.family = choice.family.trim().to_owned();
            if choice.family.is_empty() {
                self.cjk_default_font = None;
            }
        }
        if let Some(family) = &mut self.latin_cjk_font {
            *family = family.trim().to_owned();
            if family.is_empty() {
                self.latin_cjk_font = None;
            }
        }
        normalize_family(&mut self.monospace_font, &defaults.monospace_font);
        self.minimum_font_size = finite_clamp(self.minimum_font_size, 1.0, 120.0, 12.0);
        self.font_size = finite_clamp(self.font_size, self.minimum_font_size, 120.0, 20.0);
        self.font_weight = self.font_weight.clamp(200, 900);
    }

    /// Named reading faces needed by this book's normalized settings.
    pub fn selected_families(&self, writing_system: WritingSystem) -> [&str; 3] {
        let (cjk, western) = match writing_system {
            WritingSystem::Cjk => (
                self.default_cjk_font.as_str(),
                self.cjk_default_font.as_ref().map_or_else(
                    || self.default_western_family(), |choice| choice.family.as_str(),
                ),
            ),
            _ => (
                self.latin_cjk_font.as_deref().unwrap_or(&self.default_cjk_font),
                self.default_western_family(),
            ),
        };
        [cjk, western, &self.monospace_font]
    }

    #[must_use]
    pub fn default_stack(&self) -> String {
        self.default_stack_for(WritingSystem::Unknown)
    }

    #[must_use]
    pub fn default_stack_for(&self, writing_system: WritingSystem) -> String {
        match writing_system {
            WritingSystem::Cjk => {
                let (category, family) = self.cjk_default_font.as_ref().map_or_else(
                    || (self.default_font, self.default_western_family()),
                    |choice| (choice.category, choice.family.as_str()),
                );
                self.cjk_primary_reading_stack(category, &self.default_cjk_font, family)
            }
            WritingSystem::Latin | WritingSystem::Other | WritingSystem::Unknown => self
                .reading_stack(
                    self.default_font,
                    self.default_western_family(),
                    self.latin_cjk_font
                        .as_deref()
                        .unwrap_or(&self.default_cjk_font),
                ),
        }
    }

    #[must_use]
    pub fn cjk_western_override_stack(&self) -> String {
        let (category, family) = self.cjk_default_font.as_ref().map_or_else(
            || (self.default_font, self.default_western_family()),
            |choice| (choice.category, choice.family.as_str()),
        );
        self.reading_stack(category, family, &self.default_cjk_font)
    }

    fn cjk_primary_reading_stack(
        &self,
        category: ReaderDefaultFont,
        cjk_family: &str,
        western_family: &str,
    ) -> String {
        match category {
            ReaderDefaultFont::Serif => font_stack(
                [
                    cjk_family,
                    western_family,
                    "Noto Serif SC",
                    "Source Han Serif SC",
                    "Songti SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Noto Sans CJK SC",
                    "Georgia",
                    "Times New Roman",
                ],
                "serif",
            ),
            ReaderDefaultFont::SansSerif => font_stack(
                [
                    cjk_family,
                    western_family,
                    "Noto Sans SC",
                    "Source Han Sans SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Roboto",
                    "Arial",
                ],
                "sans-serif",
            ),
            ReaderDefaultFont::Other => font_stack(
                [
                    cjk_family,
                    western_family,
                    "Noto Sans SC",
                    "Source Han Sans SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Roboto",
                    "Arial",
                ],
                "sans-serif",
            ),
        }
    }

    #[must_use]
    pub fn serif_stack(&self) -> String {
        self.reading_stack(
            ReaderDefaultFont::Serif,
            &self.serif_font,
            &self.default_cjk_font,
        )
    }

    fn default_western_family(&self) -> &str {
        match self.default_font {
            ReaderDefaultFont::Serif => &self.serif_font,
            ReaderDefaultFont::SansSerif => &self.sans_serif_font,
            ReaderDefaultFont::Other => &self.other_font,
        }
    }

    fn reading_stack(
        &self,
        category: ReaderDefaultFont,
        western_family: &str,
        cjk_family: &str,
    ) -> String {
        match category {
            ReaderDefaultFont::Serif => font_stack(
                [
                    western_family,
                    cjk_family,
                    "Noto Serif SC",
                    "Source Han Serif SC",
                    "Songti SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Noto Sans CJK SC",
                    "Georgia",
                    "Times New Roman",
                ],
                "serif",
            ),
            ReaderDefaultFont::SansSerif => font_stack(
                [
                    western_family,
                    cjk_family,
                    "Noto Sans SC",
                    "Source Han Sans SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Roboto",
                    "Arial",
                ],
                "sans-serif",
            ),
            ReaderDefaultFont::Other => font_stack(
                [
                    western_family,
                    cjk_family,
                    "Noto Sans SC",
                    "Source Han Sans SC",
                    "PingFang SC",
                    "Microsoft YaHei",
                    "Roboto",
                    "Arial",
                ],
                "sans-serif",
            ),
        }
    }

    #[must_use]
    pub fn sans_serif_stack(&self) -> String {
        self.reading_stack(
            ReaderDefaultFont::SansSerif,
            &self.sans_serif_font,
            &self.default_cjk_font,
        )
    }

    #[must_use]
    pub fn monospace_stack(&self) -> String {
        self.monospace_stack_for(WritingSystem::Cjk)
    }

    fn block_stack(&self, block: &TextBlock, writing_system: WritingSystem) -> String {
        if block.style.code_role == Some(rebook_publication::CodeRole::Confirmed) {
            self.monospace_stack_for(writing_system)
        } else {
            self.default_stack_for(writing_system)
        }
    }

    fn monospace_stack_for(&self, writing_system: WritingSystem) -> String {
        font_stack(
            [
                self.monospace_font.as_str(),
                self.selected_families(writing_system)[0],
            ],
            "monospace",
        )
    }
}

impl Default for ReaderTypography {
    fn default() -> Self {
        Self {
            default_font: ReaderDefaultFont::Serif,
            default_cjk_font: "LXGW WenKai GB Screen".into(),
            serif_font: LITERATA_FAMILY.into(),
            sans_serif_font: "Arial".into(),
            other_font: String::new(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: LITERATA_FAMILY.into(),
            }),
            latin_cjk_font: None,
            monospace_font: default_monospace_font().into(),
            font_size: 20.0,
            minimum_font_size: 12.0,
            font_weight: 400,
        }
    }
}

/// Platform default shared by reader code and interface code displays.
#[must_use]
pub const fn default_monospace_font() -> &'static str {
    "Maple Mono"
}

/// Maximum number of book pages shown in one viewport.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpreadMode {
    /// Always paginate as one page per viewport.
    #[default]
    Single,
    /// Use a two-page spread when both columns can remain comfortably readable.
    Double,
    /// Paginate as single pages and present the active section as a vertical flow.
    Scroll,
}

impl SpreadMode {
    #[must_use]
    pub fn toggled(self) -> Self {
        match self {
            Self::Single => Self::Double,
            Self::Double => Self::Scroll,
            Self::Scroll => Self::Single,
        }
    }
}

impl Default for ReaderStyle {
    fn default() -> Self {
        Self {
            typography: ReaderTypography::default(),
            typesetting: ReaderTypesetting::default(),
            writing_system: WritingSystem::Unknown,
            horizontal_margin: 44.0,
            minimum_content_width: 0.0,
            minimum_horizontal_margin: 0.0,
            top_margin: DEFAULT_TOP_MARGIN,
            bottom_margin: DEFAULT_BOTTOM_MARGIN,
            column_gap: DEFAULT_COLUMN_GAP,
            minimum_paragraph_gap: 0.0,
            spread: SpreadMode::Double,
            focus_footnote_icons: false,
            website_icons: false,
            foreground: Rgba::BLACK,
            background: Rgba {
                red: 250,
                green: 248,
                blue: 243,
                alpha: 255,
            },
        }
    }
}

fn normalize_family(value: &mut String, fallback: &str) {
    *value = value.trim().to_owned();
    if value.is_empty() {
        value.push_str(fallback);
    }
}

fn finite_clamp(value: f32, minimum: f32, maximum: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(minimum, maximum)
    } else {
        fallback.clamp(minimum, maximum)
    }
}

fn optical_size_for_font(font_size: f32) -> f32 {
    (font_size * CSS_PX_TO_POINTS).clamp(MIN_OPTICAL_SIZE, MAX_OPTICAL_SIZE)
}

fn optical_size_variations(font_size: f32) -> [FontVariation; 1] {
    [FontVariation::new(
        OPTICAL_SIZE_TAG,
        optical_size_for_font(font_size),
    )]
}

fn is_western_override_char(ch: char) -> bool {
    match ch {
        '!'..='~'
        | '\u{00A2}'..='\u{00A5}'
        | '\u{00AC}'
        | '\u{00B1}'
        | '\u{00BC}'..='\u{00BE}'
        | '\u{00C0}'..='\u{00D6}'
        | '\u{00D7}'
        | '\u{00D8}'..='\u{00F6}'
        | '\u{00F7}'
        | '\u{00F8}'..='\u{00FF}'
        | '\u{0100}'..='\u{024F}'
        | '\u{1E00}'..='\u{1EFF}'
        | '\u{20A0}'..='\u{20CF}'
        | '\u{2150}'..='\u{215E}'
        | '\u{2200}'..='\u{22FF}' => true,
        _ => false,
    }
}

fn western_font_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut last_western_end: usize = 0;

    for (idx, ch) in text.char_indices() {
        let end = idx + ch.len_utf8();
        if is_western_override_char(ch) {
            if run_start.is_none() {
                run_start = Some(idx);
            }
            last_western_end = end;
        } else if matches!(ch, ' ' | '\u{00A0}') && run_start.is_some() {
            // Merge internal spaces when followed by another Western character.
        } else if let Some(start) = run_start.take() {
            ranges.push(start..last_western_end);
        }
    }
    if let Some(start) = run_start {
        ranges.push(start..last_western_end);
    }
    ranges
}

fn font_stack<'a>(families: impl IntoIterator<Item = &'a str>, generic: &str) -> String {
    let mut seen = HashSet::new();
    let mut stack = families
        .into_iter()
        .map(str::trim)
        .filter(|family| !family.is_empty())
        .filter(|family| seen.insert(family.to_ascii_lowercase()))
        .map(quote_font_family)
        .collect::<Vec<_>>();
    stack.push(generic.to_owned());
    stack.join(", ")
}

fn is_generic_font_family(family: &str) -> bool {
    matches!(
        family.to_ascii_lowercase().as_str(),
        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui"
    )
}

fn quote_font_family(family: &str) -> String {
    if is_generic_font_family(family) {
        family.to_ascii_lowercase()
    } else {
        format!("\"{}\"", family.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Resolves a CSS generic family (`"sans-serif"`, `"serif"`, `"monospace"`, etc.)
/// to the concrete system font family name that the native layout engine picks.
/// Results are cached process-wide so UI tooltips never touch font discovery per frame.
pub fn resolve_system_generic_family(generic: &str) -> Option<String> {
    use parley::fontique::GenericFamily;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    let key = generic.trim().to_ascii_lowercase();
    let parsed = GenericFamily::parse(&key)?;
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached.clone();
    }
    let mut collection = parley::fontique::Collection::new(Default::default());
    let family_ids: Vec<_> = collection.generic_families(parsed).collect();
    let resolved = family_ids
        .into_iter()
        .find_map(|id| collection.family_name(id).map(str::to_owned));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, resolved.clone());
    }
    resolved
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ReaderFontClassification {
    serif: bool,
    sans_serif: bool,
    monospace: bool,
}

fn classify_reader_font(
    panose: Option<&[u8]>,
    family_class: Option<i16>,
    fixed_pitch: bool,
) -> ReaderFontClassification {
    let panose = panose.filter(|panose| panose.len() >= 4);
    let monospace = fixed_pitch || panose.is_some_and(|panose| panose[0] == 2 && panose[3] == 9);
    if monospace {
        return ReaderFontClassification {
            monospace: true,
            ..ReaderFontClassification::default()
        };
    }
    if let Some(panose) = panose.filter(|panose| panose[0] == 2) {
        let classification = ReaderFontClassification {
            serif: matches!(panose[1], 2..=10),
            sans_serif: matches!(panose[1], 11..=15),
            monospace: false,
        };
        if classification.serif || classification.sans_serif {
            return classification;
        }
    }
    let family_class = family_class.map(|value| value.to_be_bytes()[0]);
    ReaderFontClassification {
        serif: family_class.is_some_and(|class| matches!(class, 1..=5 | 7)),
        sans_serif: family_class == Some(8),
        monospace: false,
    }
}

fn infer_reader_font_classification(family: &str) -> ReaderFontClassification {
    let normalized = family.to_ascii_lowercase();
    let words = normalized
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let has_word = |candidate| words.contains(&candidate);
    let serif = has_word("serif")
        || has_word("roman")
        || has_word("antiqua")
        || has_word("mincho")
        || ["baskerville", "bodoni", "bookman", "literata", "sitka"]
            .iter()
            .any(|prefix| normalized.starts_with(prefix));
    let sans_serif = !serif
        && (has_word("sans")
            || has_word("gothic")
            || has_word("grotesk")
            || has_word("ui")
            || ["arial", "helvetica"]
                .iter()
                .any(|prefix| normalized.starts_with(prefix)));
    ReaderFontClassification {
        serif,
        sans_serif,
        monospace: false,
    }
}

fn is_symbolic_reader_font(family: &str, panose: Option<&[u8]>, family_class: Option<i16>) -> bool {
    let family_class = family_class.map(|value| value.to_be_bytes()[0]);
    let normalized = family.to_ascii_lowercase();
    panose.is_some_and(|panose| panose.first() == Some(&5))
        || family_class == Some(12)
        || normalized.contains("math")
        || normalized.contains("symbol")
        || normalized.contains("webdings")
        || normalized.contains("wingdings")
}

pub fn inspect_font_bytes(bytes: &[u8]) -> Option<(String, String, bool)> {
    use read_fonts::TableProvider;
    use read_fonts::types::NameId;
    let font = FontRef::from_index(bytes, 0).ok()?;
    let name_table = font.name().ok()?;
    let mut en_family: Option<String> = None;
    let mut zh_family: Option<String> = None;
    for target_id in [NameId::TYPOGRAPHIC_FAMILY_NAME, NameId::FAMILY_NAME] {
        for record in name_table.name_record() {
            if record.name_id() != target_id {
                continue;
            }
            let Ok(text) = record.string(name_table.string_data()) else {
                continue;
            };
            let s: String = text.chars().collect();
            let trimmed = s.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lang = record.language_id();
            let is_zh = matches!(lang, 0x0804 | 0x0404 | 0x0C04 | 0x1004 | 0x1404)
                || trimmed.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
            if is_zh && zh_family.is_none() {
                zh_family = Some(trimmed.to_owned());
            } else if en_family.is_none() {
                en_family = Some(trimmed.to_owned());
            }
        }
        if en_family.is_some() {
            break;
        }
    }
    let family = en_family.or_else(|| zh_family.clone())?;
    let display = zh_family.unwrap_or_else(|| family.clone());
    let supports_chinese = font.cmap().ok().is_some_and(|cmap| {
        "中文字体阅读书籍测试国家学习时间"
            .chars()
            .all(|ch| cmap.map_codepoint(ch).is_some())
    });
    Some((family, display, supports_chinese))
}

fn supports_common_chinese(charmap: &parley::fontique::Charmap<'_>) -> bool {
    const COMMON_CHINESE_PROBE: &str =
        "中文字体阅读书籍测试国家学习时间这样问题繁體國學時門風龍臺灣";
    COMMON_CHINESE_PROBE
        .chars()
        .all(|character| charmap.map(character).is_some())
}

fn supports_common_latin(charmap: &parley::fontique::Charmap<'_>) -> bool {
    const COMMON_LATIN_PROBE: &str =
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    COMMON_LATIN_PROBE
        .chars()
        .all(|character| charmap.map(character).is_some())
}

fn has_only_bitmap_glyphs(font: &FontRef<'_>) -> bool {
    // Vello 0.12.1 skips unsupported bitmap masks and draws outlines instead.
    // Keep bitmap-only families out of the reader if there is no fallback.
    let mut has_bitmap = false;
    for record in font.table_directory().table_records() {
        match &record.tag().to_be_bytes() {
            b"glyf" | b"CFF " | b"CFF2" if record.length() > 0 => return false,
            b"EBDT" | b"EBLC" | b"CBDT" | b"CBLC" | b"bdat" | b"bloc" => has_bitmap = true,
            _ => {}
        }
    }
    has_bitmap
}

/// Brush carried through Parley without coupling layout to a paint backend.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TextBrush {
    pub paint: Option<rebook_publication::InlinePaint>,
    /// Inset the base ink within its reserved annotation width.
    pub ruby_inset: f32,
    pub media_reference: Option<rebook_publication::media_references::MediaKind>,
    pub color: Rgba,
    pub underline: bool,
    pub strikethrough: bool,
    pub baseline: TextBaseline,
    pub footnote_reference: bool,
    /// Stable identifier for all glyph runs produced by one semantic footnote marker.
    ///
    /// Font fallback can split a marker such as `【3】` into several glyph runs. The
    /// renderer uses this identifier to collapse those runs back into one icon.
    pub footnote_reference_group: u32,
}

impl TextBrush {
    fn new(
        color: Rgba,
        underline: bool,
        baseline: TextBaseline,
        footnote_reference_group: u32,
        media_reference: Option<rebook_publication::media_references::MediaKind>,
    ) -> Self {
        Self {
            paint: None,
            ruby_inset: 0.0,
            color,
            underline,
            strikethrough: false,
            baseline,
            footnote_reference: footnote_reference_group != 0,
            footnote_reference_group,
            media_reference,
        }
    }
}

/// Shared font bytes registered in both the native reader and the Xilem UI.
pub type ReaderFontBlob = parley::fontique::Blob<u8>;

/// One immutable paginated section.
pub struct SectionLayout {
    pub pages: Vec<PageLayout>,
    pub visible_pages: usize,
    pub continuation_offset_x: f32,
}

pub mod fixed;
mod decoration;
pub use decoration::DecorationFragment;

/// Renderer-independent display data for one page.
pub struct PageLayout {
    pub decorations: Vec<DecorationFragment>,
    pub viewport: LayoutViewport,
    pub background: Rgba,
    /// Semantic spacing that preceded the first block before pagination moved
    /// it onto this page. Paginated views discard it at the physical page edge,
    /// while continuous views can restore it when stitching pages together.
    pub leading_gap: f32,
    pub items: Vec<PageItem>,
}

/// Positioned page content.
pub enum PageItem {
    Fixed(fixed::Canvas),
    Text(TextPlacement),
    /// Background of a structured text figure; child text remains selectable.
    FigureBody(FigureBodyPlacement),
    Quote(QuotePlacement),
    Table(TablePlacement),
    Image(ImagePlacement),
    Separator(SeparatorPlacement),
}

impl PageItem {
    pub fn content_bottom(&self) -> Option<f32> {
        match self {
            PageItem::FigureBody(body) => Some(body.y + body.height),
            PageItem::Text(text) => text
                .lines
                .end
                .checked_sub(1)
                .and_then(|line| text.layout.get(line))
                .map(|line| text.origin_y + line.metrics().block_max_coord),
            PageItem::Quote(quote) => (!quote.continued_after).then_some(quote.y + quote.height),
            PageItem::Image(image) => Some(image.visible_rect().y + image.visible_rect().height),
            PageItem::Table(table) => Some(table.y + table.height),
            PageItem::Fixed(c) => Some(c.bounds.y1 as f32),
            PageItem::Separator(separator) => Some(separator.y + separator.height),
        }
    }
}

pub struct FigureBodyPlacement {
    /// Table groups retain geometry without painting a surface behind their prose.
    pub paint_background: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Child sources painted on this page, including the body's padding in focus geometry.
    pub sources: Vec<SourceRange>,
}

/// Unified-typesetting decoration for one page slice of a semantic quotation.
pub struct QuotePlacement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub continued_before: bool,
    pub continued_after: bool,
    pub fill: Rgba,
    pub accent: Rgba,
    pub sources: Vec<SourceRange>,
}

// Only standalone flow media goes through this path: inline icons and formulas
// retain their own authored metrics. Desktop book layout continues to honor CSS.
fn normalized_image_style(image: &rebook_publication::ImageBlock, raster: &RasterImage, unified: bool, fit_area: Option<(f32, f32)>) -> ImageStyle {
    let mut style = image.style;
    if let Some((width, height)) = fit_area
        && image.text_layer.is_none() && !image.formula_image && image.formula.is_none()
        && style.clip_width.is_none() && style.clip_height.is_none()
    {
        let containing_width = style.container_width.map_or(width, |v| v.resolve(width));
        if style.width.is_some_and(|v| v.resolve(containing_width) <= 0.0)
            || style.max_width.is_some_and(|v| v.resolve(containing_width) <= 0.0)
            || matches!(style.height, Some(ImageLength::Pixels(v) | ImageLength::Fraction(v)) if v <= 0.0)
            || matches!(style.max_height, Some(ImageLength::Pixels(v) | ImageLength::Fraction(v)) if v <= 0.0)
        { return style; }
        let (w, h) = raster.origin.as_ref().map_or((raster.width, raster.height), |o| (o.width, o.height));
        // Start at full content width, including low-resolution block images.
        // Only the height limit may reduce that width; preserve the ratio.
        let width = width.min(height * 0.8 * w.max(1) as f32 / h.max(1) as f32).max(1.0);
        return ImageStyle {
            width: Some(ImageLength::Pixels(width)),
            margin_before: style.margin_before,
            margin_after: style.margin_after,
            ..ImageStyle::default()
        };
    }
    if !unified || image.formula_image || image.formula.is_some() { return style; }
    let intrinsic = raster.origin.as_ref().map_or(raster.width, |o| o.width) as f32;
    let width = match style.width {
        Some(ImageLength::Pixels(w)) => w,
        Some(ImageLength::Fraction(w)) if w < 0.5 => return style,
        _ => match style.max_width { Some(ImageLength::Pixels(w)) => w, _ => return style },
    };
    if width > 0.0 && width <= 128.0 && intrinsic >= 256.0 && intrinsic >= width * 3.0
        && style.clip_width.is_none() && style.clip_height.is_none() {
        style.width = None;
        style.height = None;
        if matches!(style.max_width, Some(ImageLength::Pixels(w)) if w <= 128.0) { style.max_width = None; }
        if matches!(style.max_height, Some(ImageLength::Pixels(h)) if h <= 128.0) { style.max_height = None; }
    }
    style
}

/// Original text and ownership behind a collapsed inline reference marker.
#[derive(Clone)]
pub struct InlineCitationPlacement {
    pub owner_id: Option<u64>,
    pub website: Option<String>,
    pub owner: Option<SourceRange>,
    pub range: Range<usize>,
    pub original: String,
    pub number: u32,
}

/// A line slice from a shaped paragraph, retaining collapsed reference text.
#[derive(Clone)]
pub struct TextPlacement {
    /// Independent authored fragments sharing this paragraph's shaped text.
    /// Empty for the usual single-source paragraph.
    pub source_spans: Arc<[TextSourceSpan]>,
    pub ruby: Arc<[RubyPlacement]>,
    pub citations: Arc<[InlineCitationPlacement]>,
    pub layout: Arc<Layout<TextBrush>>,
    /// UTF-8 text shaped by Parley. Kept alongside the layout so retained
    /// renderers can map pointer hit tests back to durable source offsets.
    pub text: Arc<str>,
    /// Byte length of synthetic display text (for example a list marker) that
    /// precedes the authored source text.
    pub source_text_start: usize,
    pub lines: Range<usize>,
    pub origin_x: f32,
    pub origin_y: f32,
    /// Full horizontal measure available to this shaped block.
    pub available_width: f32,
    pub source: Option<SourceRange>,
    /// Formula rasters positioned by Parley inline boxes in this text layout.
    pub inline_images: Arc<[InlineImage]>,
}

#[derive(Clone)]
pub struct TextSourceSpan {
    /// UTF-8 byte range in the complete shaped display text.
    pub range: Range<usize>,
    pub source: SourceRange,
}

/// A character on the first line of a reflowable page. The display byte
/// identifies its shaped line even across collapsed citations and list markers.
#[derive(Clone, Debug)]
pub struct PageTextStart {
    pub source: SourceRange,
    pub text: Arc<str>,
    pub byte: usize,
    pub anchor: SourceRange,
}

impl PageTextStart {
    fn line_in(&self, prepared: &PreparedText, block: &TextBlock) -> Option<usize> {
        let matches = if prepared.source_spans.is_empty() {
            block.source.as_ref() == Some(&self.source)
        } else {
            prepared.source_spans.iter().any(|span| {
                span.source == self.source && span.range.contains(&self.byte)
            })
        };
        if !matches || self.text != prepared.text {
            return None;
        }
        prepared.lines.clone().find(|&i| {
            prepared.layout.get(i).is_some_and(|line| line.text_range().contains(&self.byte))
        })
    }
}

impl TextPlacement {
    pub fn sources(&self) -> impl Iterator<Item = &SourceRange> {
        self.source_spans.iter().map(|span| &span.source).chain(
            self.source
                .as_ref()
                .filter(|_| self.source_spans.is_empty()),
        )
    }

    pub fn source_at_byte(&self, byte: usize) -> Option<&SourceRange> {
        if self.source_spans.is_empty() {
            self.source.as_ref()
        } else {
            self.source_spans
                .iter()
                .find(|span| span.range.contains(&byte))
                .map(|span| &span.source)
        }
    }
}

fn empty_text_source_spans() -> Arc<[TextSourceSpan]> {
    static EMPTY: std::sync::OnceLock<Arc<[TextSourceSpan]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// One positioned table chunk. Large tables can produce one chunk per page.
pub struct TablePlacement {
    pub source: Option<SourceRange>,
    pub cells: Vec<TableCellPlacement>,
    pub y: f32,
    pub height: f32,
    pub continued_before: bool,
    pub continued_after: bool,
    pub border: Rgba,
    pub header_fill: Rgba,
}

/// One positioned table cell with selectable text content.
pub struct TableCellPlacement {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub header: bool,
    pub text: Option<TextPlacement>,
}

/// One raster painted at a matching Parley inline-box position.
#[derive(Clone)]
pub struct InlineImage {
    pub formula_presentation: Option<FormulaPresentation>,
    pub id: u64,
    pub image: RasterImage,
    pub width: f32,
    pub height: f32,
    /// Paint offset relative to Parley's baseline-aligned inline box.
    pub offset_y: f32,
}

/// Stable image geometry with either decoded RGBA pixels or a pixel-free
/// descriptor resolved by the interactive renderer's bounded cache.
#[derive(Clone)]
pub struct RasterImage {
    pub deferred: Option<DeferredRaster>,
    pub origin: Option<RasterOrigin>,
    pub blob: Option<peniko::Blob<u8>>,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

#[derive(Clone)]
pub struct FormulaPresentation {
    pub original: RasterImage,
    pub source: rebook_publication::MathSource,
}

/// Positioned raster image.
pub struct ImagePlacement {
    /// Authored overflow clipping in page coordinates; pixels keep their scale.
    pub clip: Option<FixedPageTextRect>,
    pub formula_presentation: Option<FormulaPresentation>,
    pub image: RasterImage,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub source: Option<SourceRange>,
    pub text_layer: Option<FixedPageTextLayer>,
    pub replacement: Option<FixedPageTextReplacementPlacement>,
}

impl ImagePlacement {
    pub fn visible_rect(&self) -> FixedPageTextRect {
        self.clip.unwrap_or(FixedPageTextRect { x:self.x, y:self.y, width:self.width, height:self.height,
        })
    }
}

/// Translated text repainted inside the original fixed-layout page image.
pub struct FixedPageTextReplacementPlacement {
    pub segments: Vec<FixedPageTextReplacementSegmentPlacement>,
}

/// One shaped translated fragment inside a fixed-page replacement overlay.
pub struct FixedPageTextReplacementSegmentPlacement {
    pub full_text: Option<Arc<str>>,
    pub rect: FixedPageTextRect,
    pub text: TextPlacement,
}

/// Positioned thematic break.
pub struct SeparatorPlacement {
    pub decoration: Option<Arc<rebook_publication::AuthoredBox>>,
    pub height: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
}

/// Stateful layout engine. Font discovery and shaping caches live for the reader session.
pub struct LayoutEngine {
    fixed_faces: fixed::Faces,
    fixed_box: Option<fixed::FlowBox>,
    formula_fonts: Vec<rebook_math::math::TextFont>,
    page_text_start: Option<PageTextStart>,
    font_context: FontContext,
    layout_context: LayoutContext<TextBrush>,
    hyphen_glyphs: hyphen_cache::HyphenGlyphCache,
    svg_options: resvg::usvg::Options<'static>,
    formula_notes_visible: bool,
    publication_languages: Vec<String>,
    publication_writing_system: WritingSystem,
    raster_target: [u32; 2],
    raster_generation: u64,
    deferred_images: bool,
    table_widths: table_widths::Cache,
}

fn should_layout_flow_block(block: &Block, reader_style: &ReaderStyle) -> bool {
    !reader_style.focus_footnote_icons || !block.is_footnote_definition()
}

fn collect_layout_blocks<'a>(
    blocks: &'a [Block],
    reader_style: &ReaderStyle,
    output: &mut Vec<&'a Block>,
) {
    for block in blocks {
        if let Block::Note(note) = block {
            let hidden = match note.kind {
                NoteBlockKind::Definition => reader_style.focus_footnote_icons,
                NoteBlockKind::Section => reader_style.typesetting.mode == TypesettingMode::Unified,
            };
            if !hidden {
                collect_layout_blocks(&note.blocks, reader_style, output);
            }
            continue;
        }
        if let Block::Figure(figure) = block && !figure.body.is_empty()
            && reader_style.typesetting.mode != TypesettingMode::Unified {
            collect_layout_blocks(&figure.body, reader_style, output);
            continue;
        }
        if should_layout_flow_block(block, reader_style) {
            output.push(block);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReaderFontFamilies {
    pub all: Vec<String>,
    pub serif: Vec<String>,
    pub sans_serif: Vec<String>,
    pub other: Vec<String>,
    pub monospace: Vec<String>,
    pub chinese: Vec<String>,
    pub latin: Vec<String>,
}

impl ReaderFontFamilies {
    /// Default downloadable families remain valid preferences while offline.
    /// Missing resources resolve through the normal platform fallback stack.
    pub fn include_downloadable_defaults(&mut self) {
        for (family, category) in [
            ("Literata", &mut self.serif),
            ("LXGW WenKai GB Screen", &mut self.chinese),
        ] {
            if !self.all.iter().any(|candidate| candidate == family) {
                self.all.push(family.into());
            }
            if !category.iter().any(|candidate| candidate == family) {
                category.push(family.into());
            }
        }
    }
    pub fn include_configured(&mut self, typography: &ReaderTypography) {
        include_available_family(&self.all, &mut self.serif, &typography.serif_font);
        include_available_family(&self.all, &mut self.sans_serif, &typography.sans_serif_font);
        include_available_family(&self.all, &mut self.other, &typography.other_font);
        include_available_family(&self.all, &mut self.monospace, &typography.monospace_font);
        if let Some(choice) = &typography.cjk_default_font {
            let category = match choice.category {
                ReaderDefaultFont::Serif => &mut self.serif,
                ReaderDefaultFont::SansSerif => &mut self.sans_serif,
                ReaderDefaultFont::Other => &mut self.other,
            };
            include_available_family(&self.all, category, &choice.family);
        }
        if let Some(family) = &typography.latin_cjk_font {
            include_available_family(&self.all, &mut self.chinese, family);
        }
    }

    /// Replaces persisted reader families that the native renderer cannot
    /// safely paint with the matching bundled default (or a validated fallback).
    pub fn repair_typography(&self, typography: &mut ReaderTypography) -> bool {
        typography.normalize();
        let defaults = ReaderTypography::default();
        let mut repaired = repair_available_family(
            &self.chinese,
            &mut typography.default_cjk_font,
            &defaults.default_cjk_font,
        ) | repair_available_family(
            &self.serif,
            &mut typography.serif_font,
            &defaults.serif_font,
        ) | repair_available_family(
            &self.sans_serif,
            &mut typography.sans_serif_font,
            &defaults.sans_serif_font,
        ) | repair_optional_family(&self.other, &mut typography.other_font)
            | repair_available_family(
                &self.monospace,
                &mut typography.monospace_font,
                &defaults.monospace_font,
            );
        if typography.default_font == ReaderDefaultFont::Other && typography.other_font.is_empty() {
            typography.default_font = ReaderDefaultFont::Serif;
            repaired = true;
        }
        let cjk_default_repaired = typography.cjk_default_font.as_mut().is_some_and(|choice| {
            let available = match choice.category {
                ReaderDefaultFont::Serif => &self.serif,
                ReaderDefaultFont::SansSerif => &self.sans_serif,
                ReaderDefaultFont::Other => &self.other,
            };
            repair_optional_family(available, &mut choice.family)
        });
        if typography
            .cjk_default_font
            .as_ref()
            .is_some_and(|choice| choice.family.is_empty())
        {
            typography.cjk_default_font = None;
        }
        let latin_cjk_repaired =
            repair_optional_family_option(&self.chinese, &mut typography.latin_cjk_font);
        repaired | cjk_default_repaired | latin_cjk_repaired
    }
}

fn repair_optional_family(available: &[String], current: &mut String) -> bool {
    if is_generic_font_family(current) {
        let normalized = current.to_ascii_lowercase();
        if *current == normalized {
            return false;
        }
        *current = normalized;
        return true;
    }
    let Some(matching) = available
        .iter()
        .find(|family| family.eq_ignore_ascii_case(current))
    else {
        let repaired = !current.is_empty();
        current.clear();
        return repaired;
    };
    if matching == current {
        false
    } else {
        current.clone_from(matching);
        true
    }
}

fn repair_optional_family_option(available: &[String], current: &mut Option<String>) -> bool {
    let Some(family) = current else {
        return false;
    };
    let repaired = repair_optional_family(available, family);
    if family.is_empty() {
        *current = None;
    }
    repaired
}

fn repair_available_family(available: &[String], current: &mut String, default: &str) -> bool {
    if is_generic_font_family(current) {
        let normalized = current.to_ascii_lowercase();
        if *current == normalized {
            return false;
        }
        *current = normalized;
        return true;
    }
    let replacement = available
        .iter()
        .find(|family| family.eq_ignore_ascii_case(current))
        .or_else(|| {
            available
                .iter()
                .find(|family| family.eq_ignore_ascii_case(default))
        })
        .or_else(|| available.first());
    let Some(replacement) = replacement else {
        return false;
    };
    if replacement == current {
        return false;
    }
    current.clone_from(replacement);
    true
}

fn include_available_family(all: &[String], category: &mut Vec<String>, family: &str) {
    let Some(available) = all
        .iter()
        .find(|available| available.eq_ignore_ascii_case(family))
    else {
        return;
    };
    if !category
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(available))
    {
        category.push(available.clone());
        category.sort_by_key(|family| family.to_lowercase());
    }
}

fn break_text_lines(layout: &mut Layout<TextBrush>, width: Option<f32>) {
    let _timing = timing::stage(timing::TimingStage::LineBreak);
    layout.break_all_lines(width);
}

impl Default for LayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared system-font discovery for formula and derived SVG raster workers.
/// Call on a worker when initializing the rendering stack, never per frame.
pub fn svg_font_database() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTS: std::sync::OnceLock<Arc<resvg::usvg::fontdb::Database>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = resvg::usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        // fontdb's system discovery has no Android implementation. Body text
        // uses fontique, but SVG text (charts/formula definitions) needs the
        // same platform fonts registered explicitly in its own shared database.
        #[cfg(target_os = "android")]
        {
            for directory in ["/system/fonts", "/product/fonts", "/system_ext/fonts", "/vendor/fonts",
                ] {
                fonts.load_fonts_dir(directory);
            }
            fonts.set_sans_serif_family("Roboto");
            fonts.set_serif_family("Noto Serif");
            fonts.set_monospace_family("Roboto Mono");
        }
        Arc::new(fonts)
    }).clone()
}

mod font_backing;
mod font_files;
pub use font_files::{shared_font_file, shared_system_font};
pub use font_backing::{FontUsage, FontBackingStats, managed_font_blob, font_backing_stats};
pub use font_backing::font_blob_family_override as managed_font_family;

impl LayoutEngine {
    pub fn new() -> Self {
        let _timing = timing::stage(timing::TimingStage::Fonts);
        static FONT_CONTEXT: std::sync::OnceLock<FontContext> = std::sync::OnceLock::new();
        let font_context = FONT_CONTEXT
            .get_or_init(|| {
                // Each engine owns registrations and a local cache. Fontique's
                // secondary weak cache shares live system file mappings.
                let mut context = FontContext::new();
                context.source_cache.make_shared();
                context
            })
            .clone();
        let svg_options = resvg::usvg::Options {
            fontdb: svg_font_database(),
            ..Default::default()
        };
        Self {
            font_context,
            formula_fonts: Vec::new(),
            page_text_start: None,
            layout_context: LayoutContext::new(),
            hyphen_glyphs: hyphen_cache::HyphenGlyphCache::default(),
            svg_options,
            formula_notes_visible: true,
            publication_languages: Vec::new(),
            publication_writing_system: WritingSystem::Unknown,
            raster_target: [2048, 2048],
            raster_generation: raster_cache::generation(),
            fixed_faces: Default::default(),
            fixed_box: None,
            deferred_images: false,
            table_widths: table_widths::Cache::default(),
        }
    }

    pub fn with_fonts(fonts: impl IntoIterator<Item = ReaderFontBlob>) -> Self {
        let _timing = timing::stage(timing::TimingStage::Fonts);
        let mut engine = Self::new();
        for font in fonts {
            let override_family = managed_font_family(font.id());
            let info_override = override_family.as_deref().map(|name| {
                parley::fontique::FontInfoOverride {
                    family_name: Some(name),
                    ..Default::default()
                }
            });
            let registered = engine.font_context.collection.register_fonts(font.clone(), info_override);
            for (id, mut faces) in registered {
                faces.sort_by_key(|face| (
                    face.style() != parley::fontique::FontStyle::Normal,
                    (face.weight().value() - 400.0).abs().to_bits(),
                ));
                if let Some(family) = engine.font_context.collection.family_name(id) {
                    engine.formula_fonts.extend(faces.into_iter().map(|face| {
                        rebook_math::math::TextFont { family: family.to_owned(), data: font.clone(), index: face.index() }
                    }));
                }
            }
        }
        engine
    }

    fn formula_fonts(&self) -> formula_raster::Fonts<'_> {
        formula_raster::Fonts {
            active: &self.formula_fonts,
            language: self.publication_languages.first().map(String::as_str),
            writing_system: self.publication_writing_system,
        }
    }

    /// Render at preview resolution with the same font selection as the page.
    pub fn render_formula(
        &self, source: &rebook_publication::MathSource, size: f32, color: &str,
        typography: &ReaderTypography,
    ) -> Result<rebook_math::math::MathResult, String> {
        self.formula_fonts().render(source, size, color, true, typography)
    }

    /// A book's foreground, prefetch and delayed refresh work share one cache
    /// lease. Clearing the cache invalidates insertion by all older leases.
    pub fn raster_cache_generation(&self) -> u64 {
        self.raster_generation
    }

    pub fn set_raster_cache_generation(&mut self, generation: u64) {
        self.raster_generation = generation;
    }

    /// Preview owners switch their own combined texture instead of inheriting
    /// notes embedded by the reading body's presentation state.
    pub fn set_formula_notes_visible(&mut self, visible: bool) {
        self.formula_notes_visible = visible;
    }

    pub fn set_deferred_images(&mut self, enabled: bool) {
        self.deferred_images = enabled;
    }

    pub fn page_text_start(&self) -> Option<&PageTextStart> {
        self.page_text_start.as_ref()
    }

    pub fn set_page_text_start(&mut self, start: Option<PageTextStart>) {
        self.page_text_start = start;
    }
    /// Lightweight worker-local counters for table layout performance audits.
    pub fn table_width_stats(&self) -> TableWidthStats {
        self.table_widths.stats()
    }
    pub fn deferred_images(&self) -> bool {
        self.deferred_images
    }

    fn load_raster(
        &self,
        source: &dyn BookSource,
        image: &ImageBlock,
    ) -> Result<RasterImage, LayoutError> {
        // Exact text overlays inspect pixels before painting. Formula geometry
        // only needs intrinsic dimensions; its original preview can load on use.
        let raster = if self.deferred_images
            && source.book().metadata.layout != RenditionLayout::PrePaginated
            && image.text_layer.is_none()
        {
            raster_cache::prepare(source, image, self.raster_target, self.raster_generation)
        } else {
            raster_cache::load(source, image, self.raster_target, self.raster_generation)
        };
        // A truncated image can have a valid header but fail during pixel decode.
        if raster.is_err() && image.href.path().starts_with(".torto/inline/") {
            return Ok(raster_cache::raster(1, 1, Arc::from([0u8; 4]), None));
        }
        raster
    }

    pub fn available_font_families(&mut self) -> Vec<String> {
        let mut families = self
            .font_context
            .collection
            .family_names()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        families.sort_by_key(|family| family.to_lowercase());
        families.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        families
    }

    pub fn available_reader_font_families(&mut self) -> ReaderFontFamilies {
        self.available_reader_font_families_with_locale(false)
    }

    pub fn available_reader_font_families_with_locale(
        &mut self,
        prefer_cjk_names: bool,
    ) -> ReaderFontFamilies {
        let _timing = timing::stage(timing::TimingStage::Fonts);
        let discovered = self.available_font_families();
        let has_cjk = |name: &str| {
            let has_kana = name.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c));
            !has_kana
                && name.chars().any(|c| {
                    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
                })
        };
        let mut deduped: Vec<String> = Vec::with_capacity(discovered.len());
        let mut seen_sources: HashMap<_, usize> = HashMap::new();
        for family_name in &discovered {
            let Some(font_info) = self
                .font_context
                .collection
                .family_by_name(family_name)
                .and_then(|family| family.default_font().cloned())
            else {
                continue;
            };
            let key = (font_info.source().id(), font_info.index());
            if let Some(&existing_idx) = seen_sources.get(&key) {
                let existing = deduped[existing_idx].as_str();
                let replace = if prefer_cjk_names {
                    has_cjk(family_name) && !has_cjk(existing)
                } else {
                    !has_cjk(family_name) && has_cjk(existing)
                };
                if replace {
                    deduped[existing_idx] = family_name.clone();
                }
            } else {
                seen_sources.insert(key, deduped.len());
                deduped.push(family_name.clone());
            }
        }
        let mut families = ReaderFontFamilies::default();
        for family_name in &deduped {
            let font_info = self
                .font_context
                .collection
                .family_by_name(family_name)
                .and_then(|family| family.default_font().cloned());
            let Some(font_info) = font_info else {
                continue;
            };
            let Some(data) = font_info.load(None) else {
                continue;
            };
            let charmap = font_info.charmap_index().charmap(data.as_ref());
            let supports_chinese = charmap
                .as_ref()
                .is_some_and(|charmap| supports_common_chinese(charmap));
            let supports_latin = charmap
                .as_ref()
                .is_some_and(|charmap| supports_common_latin(charmap));
            let Ok(font) = FontRef::from_index(data.as_ref(), font_info.index()) else {
                continue;
            };
            if has_only_bitmap_glyphs(&font) {
                continue;
            }
            let os2 = font.os2().ok();
            let is_japanese_only = os2
                .as_ref()
                .and_then(|os2| os2.ul_code_page_range_1())
                .is_some_and(|range| {
                    let jis = (range & (1 << 17)) != 0;
                    let chinese = (range & ((1 << 18) | (1 << 20))) != 0;
                    jis && !chinese
                });
            let is_excluded_chinese_fallback = family_name.starts_with('.')
                || family_name.eq_ignore_ascii_case("Arial Unicode MS");
            families.all.push(family_name.clone());
            if supports_chinese && !is_japanese_only && !is_excluded_chinese_fallback {
                families.chinese.push(family_name.clone());
            }
            let fixed_pitch = font
                .post()
                .ok()
                .is_some_and(|post| post.is_fixed_pitch() != 0);
            let panose = os2.as_ref().map(|os2| os2.panose_10());
            let family_class = os2.as_ref().map(|os2| os2.s_family_class());
            let mut classification = classify_reader_font(panose, family_class, fixed_pitch);
            if !classification.serif && !classification.sans_serif && !classification.monospace {
                classification = infer_reader_font_classification(family_name);
            }
            if classification.monospace {
                if !family_name.starts_with('.') {
                    families.monospace.push(family_name.clone());
                }
            } else if classification.serif {
                families.serif.push(family_name.clone());
            } else if classification.sans_serif {
                families.sans_serif.push(family_name.clone());
            } else if supports_latin
                && !supports_chinese
                && !is_symbolic_reader_font(family_name, panose, family_class)
            {
                families.other.push(family_name.clone());
            }
            let is_non_latin_noto = (family_name.starts_with("Noto Sans ")
                || family_name.starts_with("Noto Serif ")
                || family_name.starts_with("Noto Naskh ")
                || family_name.starts_with("Noto Nastaliq ")
                || family_name.starts_with("Noto Kufi "))
                && !matches!(
                    family_name.as_str(),
                    "Noto Sans Display" | "Noto Serif Display"
                );
            let is_decorative_or_script = panose
                .is_some_and(|p| matches!(p.first(), Some(3..=5)))
                || family_class
                    .map(|v| v.to_be_bytes()[0])
                    .is_some_and(|c| matches!(c, 10 | 12));
            let is_non_latin_script_font = os2.as_ref().is_some_and(|os2| {
                let cp_non_latin = os2.ul_code_page_range_1().is_some_and(|cp| {
                    let has_latin1 = (cp & 1) != 0;
                    let has_other = (cp & ((1 << 5) | (1 << 6) | (1 << 16) | (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20) | (1 << 21))) != 0;
                    has_other && !has_latin1
                });
                // Armenian(10), Devanagari..Khmer/Tibetan(15..=28)
                let ur1 = os2.ul_unicode_range_1();
                let ur_non_latin = (ur1 & ((1 << 10) | 0x1FFF_8000)) != 0;
                cp_non_latin || ur_non_latin
            });
            let supports_latin_ext = charmap
                .as_ref()
                .is_some_and(|cm| "ÉéÜü".chars().all(|c| cm.map(c).is_some()));
            if !family_name.starts_with('.')
                && supports_latin
                && supports_latin_ext
                && !supports_chinese
                && !is_japanese_only
                && !is_non_latin_script_font
                && !is_decorative_or_script
                && (classification.serif || classification.sans_serif)
                && !classification.monospace
                && !is_symbolic_reader_font(family_name, panose, family_class)
                && !is_non_latin_noto
                && !family_name.eq_ignore_ascii_case("Arial Unicode MS")
            {
                families.latin.push(family_name.clone());
            }
        }
        families
    }

    pub fn layout_section(
        &mut self,
        source: &dyn BookSource,
        section: &Section,
        viewport: LayoutViewport,
        reader_style: &ReaderStyle,
    ) -> Result<SectionLayout, LayoutError> {
        if let Some(index) = source
            .book()
            .sections
            .iter()
            .position(|s| s.id == section.id && s.is_fixed_canvas())
            && let Some(layout) =
                self.layout_fixed_document(source, index, viewport, reader_style)?
        {
            return Ok(layout);
        }
        self.layout_blocks(source, &section.blocks, viewport, reader_style)
    }

    /// Lays out one viewport-independent slice of a reflowable section. The
    /// reader uses this entry point for bounded fragment compilation without
    /// manufacturing synthetic authored sections.
    pub fn layout_blocks(
        &mut self,
        source: &dyn BookSource,
        blocks: &[Block],
        viewport: LayoutViewport,
        reader_style: &ReaderStyle,
    ) -> Result<SectionLayout, LayoutError> {
        self.layout_fragments(source, &[blocks], viewport, reader_style)
    }

    /// Builds a fixed-page layout with the exact geometry of the eventual
    /// raster while retaining only a single white pixel. This lets continuous
    /// PDF views reserve every physical page without decoding all page images.
    #[allow(
        clippy::cast_precision_loss,
        reason = "fixed page dimensions are bounded by the PDF raster budget"
    )]
    pub fn layout_fixed_page_placeholder(
        &mut self,
        dimensions: FixedPageDimensions,
        viewport: LayoutViewport,
        reader_style: &ReaderStyle,
    ) -> SectionLayout {
        let page_width = viewport.width as f32;
        let page_height = viewport.height as f32;
        let geometry = resolve_page_geometry(page_width, page_height, reader_style);
        let visible_pages = geometry.visible_pages;
        let continuation_offset_x = geometry.continuation_offset_x;
        let mut paginator = Paginator::new(
            viewport,
            reader_style.background,
            geometry,
            true,
            reader_style.minimum_paragraph_gap,
        );
        paginator.push_image(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: dimensions.width.max(1),
                height: dimensions.height.max(1),
                pixels: Arc::from([255_u8, 255, 255, 255]),
            },
            ImageStyle::default(),
            None,
            None,
        );
        let mut pages = paginator.finish();
        for page in &mut pages {
            for item in &mut page.items {
                if let PageItem::Image(image) = item {
                    image.image = RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 1,
                        height: 1,
                        pixels: Arc::from([255_u8, 255, 255, 255]),
                    };
                }
            }
        }
        SectionLayout {
            pages,
            visible_pages,
            continuation_offset_x,
        }
    }

    /// Continuously paginates several stable content fragments as one bounded
    /// layout segment. Fragment boundaries do not commit the partial page; the
    /// caller controls random-access cost by choosing the segment size.
    #[allow(
        clippy::cast_precision_loss,
        reason = "reader viewport dimensions are bounded far below f32's exact integer range"
    )]
    pub fn layout_fragments(
        &mut self,
        source: &dyn BookSource,
        fragments: &[&[Block]],
        viewport: LayoutViewport,
        reader_style: &ReaderStyle,
    ) -> Result<SectionLayout, LayoutError> {
        let box_width = self.fixed_box.map(|b| b.width);
        let _timing = timing::stage(timing::TimingStage::Layout);
        // Quantize variants so minor window resizing does not fill the cache.
        let physical = |size: u32| {
            (((size as f32 * viewport.raster_scale).ceil() as u32).clamp(256, 4096)).div_ceil(256)
                * 256
        };
        self.raster_target = [
            physical(viewport.width),
            physical(self.fixed_box.map_or(viewport.height, |b| b.raster_height)),
        ];
        self.publication_languages
            .clone_from(&source.book().metadata.languages);
        self.publication_writing_system = source.book().metadata.writing_system();
        let page_width = viewport.width as f32;
        let page_height = viewport.height as f32;
        let geometry = match box_width {
            Some(width) => PageGeometry {
                left: 0., top: 0., width, bottom: page_height,
                visible_pages: 1, continuation_offset_x: 0.,
            },
            None => resolve_page_geometry(page_width, page_height, reader_style),
        };
        let content_width = geometry.width;
        let visible_pages = geometry.visible_pages;
        let continuation_offset_x = geometry.continuation_offset_x;

        let center_standalone_image = box_width.is_none()
            && (source.book().metadata.layout == RenditionLayout::PrePaginated
                || fragments_are_standalone_cover(fragments, source.book().cover.as_ref()));
        let unified_reflow = reader_style.typesetting.mode == TypesettingMode::Unified
            && source.book().metadata.layout != RenditionLayout::PrePaginated;
        let media_start_offset = if unified_reflow {
            0.0
        } else {
            dominant_paragraph_start_offset(fragments, content_width)
        };
        let mut paginator = Paginator::new(
            viewport,
            reader_style.background,
            geometry,
            center_standalone_image,
            reader_style.minimum_paragraph_gap,
        );
        paginator.authored = reader_style.typesetting.mode == TypesettingMode::Book;
        paginator.media_start_offset = media_start_offset;
        if box_width.is_none() && reader_style.spread != SpreadMode::Scroll
            && source.book().metadata.layout == RenditionLayout::Reflowable
        {
            paginator.page_text_start = self.page_text_start.clone();
        }
        paginator.filled_quotes = reader_style.typesetting.quote_style == QuoteStyle::Filled;
        if paginator.filled_quotes { paginator.quote_padding = 8.0; }

        let mut layout_blocks = Vec::new();
        for blocks in fragments {
            collect_layout_blocks(blocks, reader_style, &mut layout_blocks);
        }
        let mut numbered_blocks: Vec<_> = layout_blocks
            .iter()
            .map(|block| {
                if unified_reflow {
                    numbered_semantic_footnotes(block)
                } else if let Block::Text(text) = block
                    && let Some(authored) = text.style.authored_kind
                    && text.kind != authored
                {
                    let mut original = text.clone();
                    original.kind = authored;
                    Cow::Owned(Block::Text(original))
                } else {
                    Cow::Borrowed(*block)
                }
            })
            .collect();
        let list_groups = if unified_reflow { semantic_list_groups(&layout_blocks) } else { Vec::new() };
        if unified_reflow {
            let mut groups = list_groups.clone();
            groups.extend(semantic_paragraph_groups(&layout_blocks));
            for group in groups {
                let mut next = ReferenceNumbers { number_citations: true, ..Default::default() };
                let mut previous_start = next;
                for block in &mut numbered_blocks[group] {
                    if matches!(block.as_ref(), Block::Text(t) if t.content.iter()
                        .any(|i| matches!(i, Inline::Text(r) if r.style.inline_citation != 0))) {
                        block.to_mut();
                    }
                    // Own citation-only items here; the per-block pass already
                    // owns footnotes. Leave prose without references borrowed.
                    if let Cow::Owned(block) = block {
                        if matches!(block, Block::Text(t) if t.source.is_none()) {
                            number_semantic_footnotes_from(block, &mut previous_start.clone());
                        } else {
                            previous_start = next;
                            number_semantic_footnotes_from(block, &mut next);
                        }
                    } else if !matches!(block.as_ref(), Block::Text(t) if t.source.is_none()) {
                        previous_start = next;
                    }
                }
            }
        }
        let layout_blocks: Vec<_> = numbered_blocks.iter().map(|b| b.as_ref()).collect();
        let list_insets = self.list_body_insets(&layout_blocks, &list_groups, reader_style);
        let mut block_index = 0;
        let mut floats: Vec<authored_floats::Band> = Vec::new();
        while block_index < layout_blocks.len() {
            floats.retain(|band| band.active(&paginator));
            let current = layout_blocks[block_index];
            if !unified_reflow && let Some(side) = authored_floats::side(current) {
                if floats.iter().any(|band| band.right == side) {
                    for band in floats.drain(..) {
                        band.settle(&mut paginator);
                    }
                }
                // Opposing images can share a row. Both must leave room for the
                // same following text, otherwise fall back to ordinary flow.
                let mut following = block_index + 1;
                if layout_blocks
                    .get(following)
                    .and_then(|b| authored_floats::side(b))
                    == Some(!side)
                {
                    following += 1;
                }
                if let Some(next) = layout_blocks.get(following)
                    && let Some(band) = self.try_authored_float(
                        &mut paginator,
                        source,
                        current,
                        next,
                        reader_style,
                        content_width,
                        floats.first(),
                    )?
                {
                    floats.push(band);
                    block_index += 1;
                    continue;
                }
            }
            for band in &floats {
                if !band.accepts(current) {
                    band.settle(&mut paginator);
                }
            }
            floats.retain(|band| band.active(&paginator));
            if unified_reflow
                && let (Some(Block::Image(image)), Some(Block::Text(caption))) = (
                    layout_blocks.get(block_index).copied(),
                    layout_blocks.get(block_index + 1).copied(),
                )
                && caption.kind == TextBlockKind::Caption
                && image.formula.is_none()
            {
                let captions = consecutive_captions(&layout_blocks[block_index + 1..]);
                self.push_figure(
                    &mut paginator,
                    source,
                    std::slice::from_ref(image),
                    &captions,
                    CaptionPosition::After,
                    BlockStyle::default(),
                    reader_style,
                    content_width,
                    media_start_offset,
                    true,
                )?;
                block_index += 1 + captions.len();
                continue;
            }

            if unified_reflow && let Some(group) = headings::group(&layout_blocks[block_index..]) {
                let (combined, spans) = headings::joined(group.ordinal, group.title, false);
                let resolved = resolve_text_block(&combined, reader_style, TextContext::Flow);
                let prepared = self.shape_text_from_source_with_spans(
                    source,
                    &resolved,
                    reader_style,
                    content_width,
                    spans,
                )?;
                paginator.push_text(&prepared, &resolved)?;
                if let Some(title) = group.translated_title {
                    let ordinal = group.translated_ordinal.unwrap_or(group.ordinal);
                    let (combined, _) = headings::joined(ordinal, title, true);
                    let resolved = resolve_text_block(&combined, reader_style, TextContext::Flow);
                    let prepared = self.shape_text_from_source(
                        source,
                        &resolved,
                        reader_style,
                        content_width,
                    )?;
                    paginator.push_text(&prepared, &resolved)?;
                }
                block_index += group.consumed;
                continue;
            }

            if let Some((combined, spans)) = authored_floats::join_label(&layout_blocks[block_index..]) {
                let mut resolved = resolve_text_block(&combined, reader_style, TextContext::Flow);
                let style = &mut resolved.to_mut().style;
                style.indent = 0.0;
                style.margin_start = 0.0;
                style.margin_start_fraction = 0.0;
                let prepared = self.shape_text_from_source_with_spans(
                    source, &resolved, reader_style, content_width, spans,
                )?;
                paginator.push_text(&prepared, &resolved)?;
                block_index += 2;
                continue;
            }
            let block = layout_blocks[block_index];
            match block {
                Block::Text(block) => {
                    if unified_reflow && self.push_noted_formula(&mut paginator, source, block, reader_style, content_width,
                        )? {
                        block_index += 1;
                        continue;
                    }
                    if (unified_reflow || block.style.right_equation_number)
                        && let Some((run, number)) = formula_images::only_formula(block)
                        && (unified_reflow || number.is_some())
                        && self.push_formula_image(
                            &mut paginator,
                            source,
                            &run.image,
                            block.source.clone(),
                            number.as_deref(),
                            Some(run),
                            reader_style,
                            content_width,
                        )?
                    {
                        block_index += 1;
                        continue;
                    }
                    if unified_reflow && (block.kind == TextBlockKind::Caption
                        || block.kind == TextBlockKind::QuoteAttribution && is_media_source(block)) {
                        let captions = consecutive_captions(&layout_blocks[block_index..]);
                        for (mut prepared, resolved) in self.shape_figure_captions(
                            source,
                            &captions,
                            reader_style,
                            content_width,
                            true,
                        )? {
                            if resolved.source.is_none()
                                && let Some(Block::Text(primary)) = block_index
                                    .checked_sub(1)
                                    .and_then(|i| layout_blocks.get(i).copied())
                            {
                                for citation in Arc::make_mut(&mut prepared.citations) {
                                    citation.owner.clone_from(&primary.source);
                                }
                            }
                            paginator.push_text(&prepared, &resolved)?;
                            block_index += 1;
                        }
                        continue;
                    }
                    let mut resolved = resolve_text_block(block, reader_style, TextContext::Flow);
                    if list_markers::hanging_body(block)
                        && list_insets.get(block_index).is_some_and(|inset| *inset > 0.0)
                    {
                        resolved.to_mut().style.margin_start += list_insets[block_index];
                    }
                    if !floats.is_empty() && paginator.previous_block_was_paragraph {
                        // A float is out of flow. Collapse adjacent paragraph margins
                        // across it, retaining the preceding border and padding.
                        let preceding = layout_blocks[..block_index]
                            .iter()
                            .rev()
                            .find(|block| authored_floats::side(block).is_none());
                        if let Some(Block::Text(prev)) = preceding {
                            resolved.to_mut().style.margin_before = (resolved.style.margin_before
                                - prev.style.margin_after.max(0.0))
                            .max(0.0);
                        }
                    }
                    let mut prepared = if !floats.is_empty() {
                        let rasters = self.load_inline_rasters(source, &resolved)?;
                        self.shape_text_with_sources(&resolved, reader_style, content_width, 40.0,
                            &rasters, Vec::new(), false, None, TextContext::Flow)
                    } else {
                        self.shape_text_from_source(source, &resolved, reader_style, content_width)?
                    };
                    if !floats.is_empty() {
                        authored_floats::Band::wrap(
                            &floats,
                            &mut prepared,
                            &mut paginator,
                            &resolved,
                        );
                    }
                    if block.source.is_none()
                        && let Some(Block::Text(primary)) = block_index
                            .checked_sub(1)
                            .and_then(|i| layout_blocks.get(i).copied())
                    {
                        for citation in Arc::make_mut(&mut prepared.citations) {
                            citation.owner.clone_from(&primary.source);
                        }
                    }
                    paginator.push_text(&prepared, &resolved)?;
                }
                Block::Quote(quote) => {
                    let quote_measure = |block: &TextBlock| {
                        if !unified_reflow { return (0.0, content_width); }
                        let padding = if reader_style.typesetting.quote_style == QuoteStyle::Filled {
                            8.0
                        } else {
                            // Each original/translated paragraph owns its inset even
                            // when both languages share one quotation decoration.
                            (reader_style.typography.font_size
                                * paragraph_indent_em(&reader_style.typesetting,
                                    text_display_writing_system(block, reader_style.writing_system)))
                                .max(reader_style.typography.font_size)
                                .max(QUOTE_MINIMUM_HORIZONTAL_PADDING)
                        };
                        (padding, (content_width - padding * 2.0).max(40.0))
                    };
                    let mut prepared_body = Vec::with_capacity(quote.body.len());
                    for (index, body) in quote.body.iter().enumerate() {
                        let (quote_horizontal_padding, quote_width) = quote_measure(body);
                        let mut resolved =
                            resolve_text_block(body, reader_style, TextContext::Flow);
                        if unified_reflow
                            && quote.attribution.is_none()
                            && index + 1 == quote.body.len()
                        {
                            // The card already owns its bottom padding. Keeping the unified
                            // paragraph gap after the final body paragraph would make a quote
                            // without an attribution visibly bottom-heavy.
                            resolved.to_mut().style.margin_after = 0.0;
                        }
                        let mut prepared = self.shape_text_from_source(
                            source,
                            &resolved,
                            reader_style,
                            quote_width,
                        )?;
                        if body.source.is_none() {
                            let owner = quote.body[..index]
                                .iter()
                                .rev()
                                .find_map(|t| t.source.as_ref());
                            for citation in Arc::make_mut(&mut prepared.citations) {
                                citation.owner = owner.cloned();
                            }
                        }
                        if unified_reflow {
                            prepared.start_offset += quote_horizontal_padding;
                        }
                        prepared_body.push((prepared, resolved));
                    }
                    let prepared_attribution = if let Some(attribution) = quote.attribution.as_ref()
                    {
                        let (quote_horizontal_padding, quote_width) = quote_measure(attribution);
                        let resolved =
                            resolve_text_block(attribution, reader_style, TextContext::Flow);
                        let mut prepared = self.shape_text_from_source(
                            source,
                            &resolved,
                            reader_style,
                            quote_width,
                        )?;
                        if unified_reflow {
                            prepared.start_offset += quote_horizontal_padding;
                        }
                        Some((prepared, resolved))
                    } else {
                        None
                    };
                    if unified_reflow {
                        let content_height = prepared_body
                            .iter()
                            .map(|(prepared, resolved)| {
                                prepared_flow_height(prepared)
                                    + resolved.style.margin_before.max(0.0)
                                    + resolved.style.margin_after.max(0.0)
                            })
                            .chain(prepared_attribution.iter().map(|(prepared, resolved)| {
                                prepared_flow_height(prepared)
                                    + resolved.style.margin_before.max(0.0)
                                    + resolved.style.margin_after.max(0.0)
                            }))
                            .sum::<f32>();
                        // Keep a short quote card intact. The leading outer
                        // gap and both internal paddings must fit before its
                        // trailing attribution; the final outer gap may flow
                        // naturally after the completed card.
                        paginator
                            .keep_together_if_fits(content_height + paginator.quote_padding * 3.0);
                        let sources = quote
                            .body
                            .iter()
                            .filter_map(|block| block.source.clone())
                            .chain(
                                quote
                                    .attribution
                                    .iter()
                                    .filter_map(|block| block.source.clone()),
                            )
                            .collect();
                        let outer_gap = (reader_style.typography.font_size
                            * reader_style.typesetting.paragraph_gap_em)
                            .max(if reader_style.typesetting.quote_style == QuoteStyle::Filled { 0.0 } else { QUOTE_VERTICAL_PADDING });
                        paginator.begin_quote(sources, reader_style.foreground, outer_gap);
                    }
                    for (prepared, resolved) in &prepared_body {
                        paginator.push_text(prepared, resolved.as_ref())?;
                    }
                    if let Some((prepared, resolved)) = &prepared_attribution {
                        paginator.push_text(prepared, resolved.as_ref())?;
                    }
                    if unified_reflow {
                        paginator.end_quote();
                    }
                }
                Block::Table(table) => {
                    let captions = table_captions::presentation(table, unified_reflow);
                    let gap = reader_style.typography.font_size
                        * reader_style.typesetting.caption_gap_em;
                    if unified_reflow && let Some(view) = &table.visualization {
                        if view.active {
                            if let Some(href) = &view.href {
                                for (prepared, text) in self.shape_captions_with_join(
                                    source,
                                    &captions.before,
                                    reader_style,
                                    content_width,
                                    true,
                                    None,
                                )? {
                                    paginator.push_text(&prepared, text.as_ref())?;
                                }
                                let image = rebook_publication::ImageBlock {
                                    decoration: None,
                                    ocr_text: None,
                                    formula_image: false,
                                    formula: None,
                                    href: href.clone(),
                                    alt: String::new(),
                                    style: Default::default(),
                                    source: table.source.clone(),
                                    text_layer: None,
                                };
                                let raster = self.load_raster(source, &image)?;
                                // Chart controls live outside the reading flow.
                                // Use the same title/source gaps as the grid.
                                paginator.push_image_with_gaps(raster, image.style, image.source, None,
                                    if captions.before.is_empty() { IMAGE_BLOCK_GAP } else { gap },
                                    if captions.after.is_empty() { IMAGE_BLOCK_GAP } else { gap });
                                for (prepared, text) in self.shape_captions_with_join(
                                    source,
                                    &captions.after,
                                    reader_style,
                                    content_width,
                                    true,
                                    None,
                                )? {
                                    paginator.push_text(&prepared, text.as_ref())?;
                                }
                            }
                            block_index += 1;
                            continue;
                        }
                    }
                    let width = (content_width - media_start_offset).max(1.0);
                    let mut prepared = if captions.skip_title || captions.skip_sources > 0 {
                        self.shape_table_rows(source,
                            &table.rows[usize::from(captions.skip_title)..table.rows.len() - captions.skip_sources],
                            reader_style, width,
                        )?
                    } else {
                        self.shape_table(source, table, reader_style, width)?
                    };
                    prepared.source = table.source.clone();
                    if captions.before.is_empty() && captions.after.is_empty()
                        || prepared.row_heights.is_empty()
                    {
                        paginator.push_table(&prepared, 0.0);
                        block_index += 1;
                        continue;
                    }
                    let mut before = self.shape_captions_with_join(
                        source,
                        &captions.before,
                        reader_style,
                        width,
                        unified_reflow,
                        captions
                            .join
                            .filter(|(after, _)| !after)
                            .map(|(_, index)| index),
                    )?;
                    let mut after = self.shape_captions_with_join(
                        source,
                        &captions.after,
                        reader_style,
                        width,
                        unified_reflow,
                        captions
                            .join
                            .filter(|(after, _)| *after)
                            .map(|(_, index)| index),
                    )?;
                    let height = |texts: &[(PreparedText, Cow<'_, TextBlock>)]| {
                        texts
                            .iter()
                            .map(|(text, block)| {
                                prepared_flow_height(text)
                                    + block.style.margin_before.max(0.0)
                                    + block.style.margin_after.max(0.0)
                            })
                            .sum::<f32>()
                    };
                    if unified_reflow {
                        let media_width = prepared.column_widths.iter().sum();
                        self.align_media_sources(source, &mut before, reader_style, width, media_width,
                        )?;
                        self.align_media_sources(source, &mut after, reader_style, width, media_width,
                        )?;
                    }
                    let before_gap = if before.is_empty() { 0.0 } else { gap };
                    let before_height = height(&before) + before_gap;
                    let after_height = height(&after) + if after.is_empty() { 0.0 } else { gap };
                    let outer_gap = prepared.block_gap;
                    paginator.prepare_group(
                        before_height + prepared.row_heights.iter().sum::<f32>() + after_height,
                        outer_gap,
                    );
                    if !before.is_empty() {
                        let first_end = next_safe_table_break(&prepared, 0);
                        paginator.keep_together_if_fits(
                            before_height + prepared.row_heights[..first_end].iter().sum::<f32>(),
                        );
                    }
                    for (text, block) in &before {
                        paginator.push_text(text, block.as_ref())?;
                    }
                    paginator.add_semantic_spacing(before_gap);
                    prepared.block_gap = 0.0;
                    paginator.push_table(&prepared, after_height);
                    if !after.is_empty() {
                        paginator.add_semantic_spacing(gap);
                    }
                    for (text, block) in &after {
                        paginator.push_text(text, block.as_ref())?;
                    }
                    paginator.ensure_minimum_spacing(outer_gap);
                }
                Block::Image(image) => {
                    if unified_reflow
                        && self.push_formula_image(
                            &mut paginator,
                            source,
                            image,
                            image.source.clone(),
                            None,
                            None,
                            reader_style,
                            content_width,
                        )?
                    {
                        block_index += 1;
                        continue;
                    }
                    let raster = self.load_raster(source, image)?;
                    let formula_presentation = (!unified_reflow)
                        .then(|| image.formula.as_ref())
                        .flatten()
                        .map(|formula| FormulaPresentation {
                            original: raster.clone(),
                            source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
                        });
                    let fit = (reader_style.typesetting.fit_block_images && source.book().metadata.layout == RenditionLayout::Reflowable)
                        .then_some(((paginator.width - paginator.media_start_offset).max(1.0), paginator.bottom - paginator.top));
                    let mut image_style = normalized_image_style(image, &raster, unified_reflow, fit);
                    if unified_reflow {
                        let gap = reader_style.typography.font_size
                            * reader_style.typesetting.media_gap_em;
                        image_style.margin_before = gap;
                        image_style.margin_after = gap;
                    }
                    if paginator.image_visible_size(&raster, image_style) == (0.0,0.0) {
                        block_index += 1;
                        continue;
                    }
                    let replacements = paginator.push_image(
                        raster,
                        image_style,
                        image.source.clone(),
                        image.text_layer.clone(),
                    );
                    if let Some(PageItem::Image(placed)) = paginator.items.last_mut() {
                        placed.formula_presentation = formula_presentation;
                    }
                    for replacement in replacements {
                        let prepared =
                            self.shape_fixed_page_replacement(&replacement, reader_style);
                        paginator.push_fixed_page_replacement(&prepared, replacement)?;
                    }
                }
                Block::Figure(figure) if !figure.body.is_empty() => {
                    self.push_text_figure(
                    &mut paginator, source, figure, reader_style)?
                }
                Block::Figure(figure) => self.push_figure(
                    &mut paginator,
                    source,
                    &figure.images,
                    &figure.captions,
                    figure.caption_position,
                    figure.style.clone(),
                    reader_style,
                    content_width,
                    media_start_offset,
                    unified_reflow,
                )?,
                Block::Separator(separator)
                    if paginator.authored && separator.style.decoration.is_some() =>
                {
                    let style = &separator.style;
                    let height = style
                        .decoration
                        .as_ref()
                        .unwrap()
                        .height
                        .max(1.)
                        .min(paginator.bottom - paginator.top);
                    paginator.add_spacing(style.margin_before);
                    if paginator.cursor_y + height > paginator.bottom
                        && paginator.column_has_content
                    {
                        paginator.advance_column()
                    }
                    paginator
                        .items
                        .push(PageItem::Separator(SeparatorPlacement {
                            decoration: style.decoration.clone(),
                            height,
                            x: paginator.left,
                            y: paginator.cursor_y,
                            width: paginator.width,
                        }));
                    paginator.cursor_y += height;
                    paginator.column_has_content = true;
                    paginator.add_spacing(style.margin_after);
                }
                Block::Separator(separator) => {
                    if !unified_reflow || separator.in_quote || separator.kind == SeparatorKind::AuthoredSpacing {
                        match separator.kind {
                            SeparatorKind::Symbols => {
                                if let Some(text) = &separator.text {
                                    let prepared = self.shape_text_from_source(
                                        source,
                                        text,
                                        reader_style,
                                        content_width,
                                    )?;
                                    paginator.push_text(&prepared, text)?;
                                }
                            }
                            SeparatorKind::AuthoredSpacing => paginator.ensure_minimum_spacing(
                                separator.style.margin_before.max(0.0)
                                    + reader_style.typography.font_size * separator.style.line_height.max(0.0)
                                    + separator.style.margin_after.max(0.0),
                            ),
                            SeparatorKind::Spacing => paginator.ensure_minimum_spacing(
                                separator.style.margin_before.max(0.0)
                                    + reader_style.typography.font_size
                                        * separator.style.line_height.max(1.0)
                                    + separator.style.margin_after.max(0.0),
                            ),
                            SeparatorKind::Rule => paginator.push_separator(),
                            SeparatorKind::Ornament => {
                                if let Some(image) = &separator.image {
                                    let raster = self.load_raster(source, image)?;
                                    let replacements = paginator.push_image(
                                        raster,
                                        image.style,
                                        image.source.clone(),
                                        image.text_layer.clone(),
                                    );
                                    for replacement in replacements {
                                        let prepared = self.shape_fixed_page_replacement(
                                            &replacement,
                                            reader_style,
                                        );
                                        paginator
                                            .push_fixed_page_replacement(&prepared, replacement)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Block::LineBreak => paginator.ensure_minimum_spacing(
                    reader_style.typography.font_size
                        * if unified_reflow {
                            unified_body_line_height(reader_style.writing_system)
                        } else {
                            reader_style.typesetting.body_line_height
                        },
                ),
                Block::PageBreak => paginator.force_page(),
                Block::Note(_) => unreachable!("note blocks are flattened before layout"),
            }
            block_index += 1;
        }

        let mut pages = paginator.finish();
        if reader_style.typesetting.mode == TypesettingMode::Book {
            self.decorate(source, &layout_blocks, geometry, &mut pages);
        }
        Ok(SectionLayout {
            pages,
            visible_pages,
            continuation_offset_x,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn push_figure(
        &mut self,
        paginator: &mut Paginator,
        source: &dyn BookSource,
        figure_images: &[ImageBlock],
        figure_captions: &[TextBlock],
        caption_position: CaptionPosition,
        figure_style: BlockStyle,
        reader_style: &ReaderStyle,
        content_width: f32,
        media_start_offset: f32,
        unified_reflow: bool,
    ) -> Result<(), LayoutError> {
        let authored_outer_gap = figure_images
            .iter()
            .map(|image| image.style.margin_before.max(image.style.margin_after))
            .fold(0.0, f32::max)
            .max(figure_style.margin_before)
            .max(figure_style.margin_after);
        let mut images = Vec::with_capacity(figure_images.len());
        for image in figure_images {
            let raster = self.load_raster(source, image)?;
            let fit = (reader_style.typesetting.fit_block_images && source.book().metadata.layout == RenditionLayout::Reflowable)
                .then_some((content_width, paginator.bottom - paginator.top));
            let mut style = normalized_image_style(image, &raster, unified_reflow, fit);
            // The figure owns its outer spacing. Keeping authored margins on each
            // child would double the gap between an image and its caption.
            style.margin_before = 0.0;
            style.margin_after = 0.0;
            images.push((raster, style, image));
        }
        let split = match caption_position {
            CaptionPosition::Before => figure_captions.len(),
            CaptionPosition::After => 0,
            CaptionPosition::Split(index) => index.min(figure_captions.len()),
        };
        let mut before_captions = self.shape_figure_captions(
            source,
            &figure_captions[..split],
            reader_style,
            (content_width - media_start_offset).max(1.0),
            unified_reflow,
        )?;
        let mut after_captions = self.shape_figure_captions(
            source,
            &figure_captions[split..],
            reader_style,
            (content_width - media_start_offset).max(1.0),
            unified_reflow,
        )?;
        if unified_reflow {
            let width = (content_width - media_start_offset).max(1.0);
            let media_width = images.iter().map(|(raster, style, _)| paginator.image_visible_size(raster, *style).0).fold(0.0, f32::max);
            self.align_media_sources(source, &mut before_captions, reader_style, width, media_width,
            )?;
            self.align_media_sources(source, &mut after_captions, reader_style, width, media_width,
            )?;
        }
        let outer_gap = if unified_reflow {
            reader_style.typography.font_size * reader_style.typesetting.media_gap_em
        } else {
            authored_outer_gap.max(IMAGE_BLOCK_GAP)
        };
        let caption_gap = if unified_reflow {
            reader_style.typography.font_size * reader_style.typesetting.caption_gap_em
        } else {
            6.0
        };
        let image_height = images
            .iter()
            .map(|(raster, style, _)| paginator.image_visible_size(raster, *style).1)
            .sum::<f32>();
        let caption_height = before_captions
            .iter().chain(&after_captions)
            .map(|(prepared, resolved)| {
                prepared_text_height(prepared)
                    + resolved.style.margin_before.max(0.0)
                    + resolved.style.margin_after.max(0.0)
            })
            .sum::<f32>();
        let internal_image_gaps = caption_gap * images.len().saturating_sub(1) as f32;
        let image_caption_gap = if images.is_empty() {
            0.0
        } else {
            caption_gap * (usize::from(!before_captions.is_empty()) + usize::from(!after_captions.is_empty())) as f32
        };
        paginator.prepare_group(
            image_height + caption_height + internal_image_gaps + image_caption_gap,
            outer_gap,
        );

        let push_images = |paginator: &mut Paginator,
                           engine: &mut LayoutEngine|
         -> Result<(), LayoutError> {
            for (index, (raster, style, image)) in images.iter().enumerate() {
                if index > 0 {
                    paginator.add_semantic_spacing(caption_gap);
                }
                let replacements = paginator.push_image_with_gaps(
                    raster.clone(),
                    *style,
                    image.source.clone(),
                    image.text_layer.clone(),
                    0.0,
                    0.0,
                );
                for replacement in replacements {
                    let prepared = engine.shape_fixed_page_replacement(&replacement, reader_style);
                    paginator.push_fixed_page_replacement(&prepared, replacement)?;
                }
            }
            Ok(())
        };
        for (prepared, resolved) in &before_captions {
            paginator.push_text(prepared, resolved.as_ref())?;
        }
        if !before_captions.is_empty() && !images.is_empty() {
            paginator.add_semantic_spacing(caption_gap);
        }
        push_images(paginator, self)?;
        if !after_captions.is_empty() && !images.is_empty() {
            paginator.add_semantic_spacing(caption_gap);
        }
        for (prepared, resolved) in &after_captions {
            paginator.push_text(prepared, resolved.as_ref())?;
        }
        paginator.ensure_minimum_spacing(outer_gap);
        Ok(())
    }

    #[cfg(test)]
    fn shape_text(
        &mut self,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
    ) -> PreparedText {
        self.shape_text_with_min_width(block, reader_style, content_width, 40.0)
    }

    fn shape_text_from_source(
        &mut self,
        source: &dyn BookSource,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
    ) -> Result<PreparedText, LayoutError> {
        self.shape_text_from_source_with_spans(
            source,
            block,
            reader_style,
            content_width,
            Vec::new(),
        )
    }

    fn shape_text_from_source_with_spans(
        &mut self,
        source: &dyn BookSource,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        source_spans: Vec<TextSourceSpan>,
    ) -> Result<PreparedText, LayoutError> {
        let normalized = list_markers::normalize(
            block, reader_style.typesetting.mode == TypesettingMode::Unified,
        );
        let block = normalized.as_ref();
        let rasters = self.load_inline_rasters(source, block)?;
        Ok(self.shape_text_with_sources(
            block,
            reader_style,
            content_width,
            40.0,
            &rasters,
            source_spans,
            true,
            self.deferred_images
                .then_some((source, self.raster_generation)),
            TextContext::Flow,
        ))
    }

    fn load_inline_rasters(
        &self,
        source: &dyn BookSource,
        block: &TextBlock,
    ) -> Result<Vec<Option<RasterImage>>, LayoutError> {
        if !block
            .content
            .iter()
            .any(|inline| matches!(inline, Inline::Image(_)))
        {
            return Ok(Vec::new());
        }
        let mut rasters = Vec::with_capacity(block.content.len());
        for inline in &block.content {
            rasters.push(match inline {
                Inline::Image(run) => Some(self.load_raster(source, &run.image)?),
                Inline::Text(_) | Inline::Ruby(_) | Inline::Math(_) | Inline::Break => None,
            });
        }
        Ok(rasters)
    }

    #[cfg(test)]
    fn shape_figure_caption<'a>(
        &mut self,
        source: &dyn BookSource,
        caption: &'a TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        unified_reflow: bool,
        compound_caption: bool,
    ) -> Result<(PreparedText, Cow<'a, TextBlock>), LayoutError> {
        self.shape_caption_with_emphasis(
            source,
            caption,
            reader_style,
            content_width,
            unified_reflow,
            compound_caption,
            None,
        )
    }

    fn shape_caption_with_emphasis<'a>(
        &mut self,
        source: &dyn BookSource,
        caption: &'a TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        unified_reflow: bool,
        compound_caption: bool,
        preserve_bold: Option<bool>,
    ) -> Result<(PreparedText, Cow<'a, TextBlock>), LayoutError> {
        let note = caption.kind != TextBlockKind::Caption;
        let source_note = is_media_source(caption);
        let mut resolved = if unified_reflow && note {
            let mut text = caption.clone();
            text.kind = TextBlockKind::Caption;
            let mut resolved = resolve_text_block_with_caption_emphasis(
                &text,
                reader_style,
                TextContext::Flow,
                preserve_bold,
            )
            .into_owned();
            resolved.style.align = if source_note { TextAlignment::End } else {
                caption.style.authored_alignment.unwrap_or(TextAlignment::Start)
            };
            if source_note { resolved.style.logical_alignment = false; }
            Cow::Owned(resolved)
        } else {
            resolve_text_block_with_caption_emphasis(
                caption,
                reader_style,
                TextContext::Flow,
                preserve_bold,
            )
        };
        let authored_alignment = caption_authored_alignment(caption, compound_caption);
        if unified_reflow && !note {
            resolved.to_mut().style.align = authored_alignment.unwrap_or(TextAlignment::Center);
        }
        if unified_reflow && note {
            media_captions::neutral_source(resolved.to_mut());
            let value: String = caption.content.iter().flat_map(Inline::text_runs).map(|r|r.text.as_str()).collect();
            let mut color = reader_style.foreground;
            if rebook_publication::media_notes::is_annotation(&value) {
                color.alpha = ((color.alpha as f32) * 0.7).round() as u8;
            }
            for inline in &mut resolved.to_mut().content {
                match inline {
                    Inline::Text(run) => run.style.color = color,
                    Inline::Ruby(ruby) => ruby.base.iter_mut().chain(ruby.annotation.iter_mut()).for_each(|run| run.style.color = color),
                    _ => {}
                }
            }
        }
        let mut prepared =
            self.shape_text_from_source(source, &resolved, reader_style, content_width)?;
        if unified_reflow
            && ((source_note && content_visible_lines(&prepared).take(2).count() > 1)
                || (!note && authored_alignment.is_none() && caption_has_natural_wrap(&prepared)))
        {
            resolved.to_mut().style.align = TextAlignment::Start;
            prepared =
                self.shape_text_from_source(source, &resolved, reader_style, content_width)?;
        }
        if unified_reflow {
            prepared.lines = edge_content_lines(&prepared);
        }
        Ok((prepared, resolved))
    }

    fn shape_figure_captions<'a>(
        &mut self,
        source: &dyn BookSource,
        captions: &'a [TextBlock],
        reader_style: &ReaderStyle,
        content_width: f32,
        unified_reflow: bool,
    ) -> Result<Vec<(PreparedText, Cow<'a, TextBlock>)>, LayoutError> {
        // Translation inserts each companion after its original. Compose a
        // split label/title within each language, never across the two.
        if unified_reflow {
            let companion = |original: &TextBlock, candidate: &TextBlock| {
                candidate.source.is_none()
                    && candidate.kind == original.kind
                    && original.source.as_ref().is_some_and(|source| {
                        candidate.style.reference_owner
                            == Some(rebook_publication::source_block_identity(source))
                    })
            };
            let mut ordered = Vec::with_capacity(captions.len());
            let mut changed = false;
            let mut i = 0;
            while i < captions.len() {
                if let Some(parts) = captions.get(i..i + 4)
                    && caption_labels::standalone_label(&parts[0].content)
                    && !parts[0].style.hard_break_after
                    && parts[0].kind == TextBlockKind::Caption
                    && parts[2].kind == TextBlockKind::Caption
                    && !caption_labels::standalone_label(&parts[2].content)
                    && companion(&parts[0], &parts[1])
                    && companion(&parts[2], &parts[3])
                {
                    ordered.extend([
                        parts[0].clone(),
                        parts[2].clone(),
                        parts[1].clone(),
                        parts[3].clone(),
                    ]);
                    i += 4;
                    changed = true;
                } else {
                    ordered.push(captions[i].clone());
                    i += 1;
                }
            }
            if changed {
                return self
                    .shape_captions_with_join(
                        source,
                        &ordered,
                        reader_style,
                        content_width,
                        true,
                        None,
                    )
                    .map(|group| {
                        group
                            .into_iter()
                            .map(|(text, block)| (text, Cow::Owned(block.into_owned())))
                            .collect()
                    });
            }
        }
        self.shape_captions_with_join(
            source,
            captions,
            reader_style,
            content_width,
            unified_reflow,
            None,
        )
    }

    fn shape_captions_with_join<'a>(
        &mut self,
        source: &dyn BookSource,
        captions: &'a [TextBlock],
        reader_style: &ReaderStyle,
        content_width: f32,
        unified_reflow: bool,
        join: Option<usize>,
    ) -> Result<Vec<(PreparedText, Cow<'a, TextBlock>)>, LayoutError> {
        let mut shaped = Vec::with_capacity(captions.len());
        let mut automatic_caption_flags = Vec::with_capacity(captions.len());
        // Several styled inline runs (for example a bold figure number followed
        // by normal prose) are still an ordinary caption. Separate caption
        // blocks form a compound structure whose authored alignments matter.
        let compound_caption = captions
            .iter()
            .filter(|caption| caption.kind == TextBlockKind::Caption)
            .take(2)
            .count()
            > 1;
        let preserve_bold = caption_labels::preserve_group_bold(captions);
        let mut index = 0;
        while index < captions.len() {
            let caption = &captions[index];
            automatic_caption_flags.push(
                caption.kind == TextBlockKind::Caption
                    && caption_authored_alignment(caption, compound_caption).is_none(),
            );
            let inline_label = caption.kind == TextBlockKind::Caption
                && !caption.style.hard_break_after
                && caption_labels::standalone_label(&caption.content)
                && captions.get(index + 1).is_some_and(|next| {
                    next.kind == TextBlockKind::Caption
                        && caption.source.is_some() == next.source.is_some()
                        && !caption_labels::standalone_label(&next.content)
                });
            if (join == Some(index) || join.is_none() && inline_label)
                && unified_reflow
                && captions.get(index + 1).is_some_and(|title| {
                    // Joining must not erase either block's authored alignment,
                    // including physical left/right versus logical start/end.
                    caption.style.authored_alignment == title.style.authored_alignment
                        && (caption.style.authored_alignment.is_none()
                            || caption.style.logical_alignment == title.style.logical_alignment)
                })
            {
                let label = resolve_text_block_with_caption_emphasis(
                    caption,
                    reader_style,
                    TextContext::Flow,
                    Some(preserve_bold),
                );
                let title = resolve_text_block_with_caption_emphasis(
                    &captions[index + 1],
                    reader_style,
                    TextContext::Flow,
                    Some(preserve_bold),
                );
                let mut combined = title.into_owned();
                combined.style.align =
                    caption_authored_alignment(&captions[index + 1], compound_caption)
                        .unwrap_or(TextAlignment::Center);
                let title_content = std::mem::take(&mut combined.content);
                combined.content = table_captions::join_content(&label.content, &title_content);
                let title_start = label.content.len() + 1;
                let mut spans = Vec::with_capacity(2);
                for (range, source) in [
                    (0..label.content.len(), &label.source),
                    (title_start..combined.content.len(), &combined.source),
                ] {
                    if let Some(source) = source {
                        spans.push(TextSourceSpan {
                            range,
                            source: source.clone(),
                        });
                    }
                }
                let mut prepared = self.shape_text_from_source_with_spans(
                    source,
                    &combined,
                    reader_style,
                    content_width,
                    spans,
                )?;
                if caption_authored_alignment(&combined, compound_caption).is_none()
                    && caption_has_natural_wrap(&prepared)
                {
                    combined.style.align = TextAlignment::Start;
                    let sources = Arc::clone(&prepared.source_spans);
                    prepared = self.shape_text_from_source(
                        source,
                        &combined,
                        reader_style,
                        content_width,
                    )?;
                    prepared.source_spans = sources;
                }
                prepared.lines = edge_content_lines(&prepared);
                shaped.push((prepared, Cow::Owned(combined)));
                index += 2;
            } else {
                shaped.push(self.shape_caption_with_emphasis(
                    source,
                    caption,
                    reader_style,
                    content_width,
                    unified_reflow,
                    compound_caption,
                    Some(preserve_bold),
                )?);
                index += 1;
            }
        }
        // The semantic caption can consist of several authored paragraphs (or
        // bilingual companions). Authored breaks do not make it a long caption;
        // only a soft wrap in an automatically aligned fragment switches the
        // automatic parts. Explicit author declarations stay independent.
        if unified_reflow
            && shaped
                .iter()
                .zip(automatic_caption_flags.iter().copied())
                .filter(|(_, caption)| *caption)
                .any(|((text, _), _)| caption_has_natural_wrap(text))
        {
            for ((prepared, resolved), automatic) in shaped.iter_mut().zip(automatic_caption_flags)
            {
                if automatic && resolved.style.align != TextAlignment::Start {
                    resolved.to_mut().style.align = TextAlignment::Start;
                    let sources = Arc::clone(&prepared.source_spans);
                    *prepared =
                        self.shape_text_from_source(source, resolved, reader_style, content_width)?;
                    prepared.source_spans = sources;
                    prepared.lines = edge_content_lines(prepared);
                }
            }
        }
        let source_parts = captions.iter().filter(|caption| is_media_source(caption)).count();
        if unified_reflow && source_parts > 1 {
            for (prepared, resolved) in &mut shaped {
                if is_media_source(resolved) && resolved.style.align != TextAlignment::Start {
                    resolved.to_mut().style.align = TextAlignment::Start;
                    let sources = Arc::clone(&prepared.source_spans);
                    *prepared = self.shape_text_from_source(source, resolved, reader_style, content_width)?;
                    prepared.source_spans = sources;
                    prepared.lines = edge_content_lines(prepared);
                }
            }
        }
        Ok(shaped)
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "table spans are clamped to 64 and publication rows are bounded by input limits"
    )]
    fn shape_table(
        &mut self,
        source: &dyn BookSource,
        table: &TableBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
    ) -> Result<PreparedTable, LayoutError> {
        self.shape_table_rows(source, &table.rows, reader_style, content_width)
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "table spans are clamped by the parser"
    )]
    fn shape_table_rows(
        &mut self,
        source: &dyn BookSource,
        rows: &[rebook_publication::TableRow],
        reader_style: &ReaderStyle,
        content_width: f32,
    ) -> Result<PreparedTable, LayoutError> {
        let row_count = rows.len();
        let mut occupied = vec![Vec::<bool>::new(); row_count];
        let mut grid_cells = Vec::new();
        let mut column_count = 0;
        for (row_index, row) in rows.iter().enumerate() {
            let mut column = 0;
            for cell in &row.cells {
                while occupied[row_index].get(column).copied().unwrap_or(false) {
                    column += 1;
                }
                let column_span = usize::from(cell.column_span.max(1));
                let row_span = usize::from(cell.row_span.max(1)).min(row_count - row_index);
                let end_column = column.saturating_add(column_span);
                for row in occupied.iter_mut().skip(row_index).take(row_span) {
                    row.resize(row.len().max(end_column), false);
                    row[column..end_column].fill(true);
                }
                column_count = column_count.max(end_column);
                grid_cells.push((row_index, row_span, column, column_span, cell));
                column = end_column;
            }
        }
        if column_count == 0 || row_count == 0 {
            return Ok(PreparedTable::default());
        }
        // Decode once per cell through the shared cache, then reuse the same
        // handles for column measurement and final shaping at the cell width.
        let rasters = grid_cells
            .iter()
            .map(|(_, _, _, _, cell)| self.load_inline_rasters(source, &cell.text))
            .collect::<Result<Vec<_>, _>>()?;
        let table_metrics = resolve_table_metrics(reader_style);
        let unified = reader_style.typesetting.mode == TypesettingMode::Unified;
        let equal_column_width = content_width / column_count as f32;
        let (column_widths, measured_cells) = if unified {
            self.adaptive_table_column_widths(
                source,
                &grid_cells,
                &rasters,
                column_count,
                content_width,
                reader_style,
                table_metrics,
            )
        } else {
            (
                vec![equal_column_width; column_count],
                std::iter::repeat_with(|| None)
                    .take(grid_cells.len())
                    .collect(),
            )
        };
        let minimum_row_height = (reader_style.typography.font_size * table_metrics.font_scale)
            .mul_add(table_metrics.line_height, table_metrics.cell_padding * 2.0);
        let mut row_heights = vec![minimum_row_height; row_count];
        let mut cells = Vec::with_capacity(grid_cells.len());
        let mut inferred_alignment = grid_cells.iter().any(|(_, _, _, _, cell)| {
            table_alignment::allows_default(cell, unified)
        }).then(|| table_alignment::Columns::new(column_count, unified));
        for (((row, row_span, column, column_span, cell), rasters), measured) in
            grid_cells.into_iter().zip(&rasters).zip(measured_cells)
        {
            let block = table_cell_text_block(cell);
            let block = resolve_text_block(&block, reader_style, TextContext::Table).into_owned();
            let cell_width = column_widths[column..column + column_span]
                .iter()
                .sum::<f32>();
            let text_width = (cell_width - table_metrics.cell_padding * 2.0).max(20.0);
            let mut text = if let Some(measured) = measured {
                Self::reflow_table_cell(measured, &block, text_width, 8.0)
            } else {
                self.shape_table_cell(
                    &block,
                    reader_style,
                    text_width,
                    8.0,
                    rasters,
                    self.deferred_images
                        .then_some((source, self.raster_generation)),
                )
            };
            if unified {
                // Ignore empty publisher wrappers at cell edges while retaining
                // the complete source text and deliberate internal line breaks.
                text.lines = edge_content_lines(&text);
            }
            let required_height = prepared_text_height(&text) + table_metrics.cell_padding * 2.0;
            if row_span == 1 {
                row_heights[row] = row_heights[row].max(required_height);
            }
            if let Some(align) = &mut inferred_alignment {
                align.observe(cells.len(), column, cell, &text);
            }
            cells.push(PreparedTableCell {
                row,
                row_span,
                column,
                column_span,
                header: cell.header,
                source: block.source.clone(),
                text,
                required_height,
            });
        }
        if let Some(align) = inferred_alignment {
            align.apply(&mut cells);
        }
        for cell in cells.iter().filter(|cell| cell.row_span > 1) {
            let current = row_heights[cell.row..cell.row + cell.row_span]
                .iter()
                .sum::<f32>();
            if cell.required_height > current {
                let addition = (cell.required_height - current) / cell.row_span as f32;
                for height in &mut row_heights[cell.row..cell.row + cell.row_span] {
                    *height += addition;
                }
            }
        }
        Ok(PreparedTable {
            source: None,
            horizontal_offset: centered_table_offset(unified, content_width, &column_widths),
            column_widths,
            row_heights,
            cells,
            cell_padding: table_metrics.cell_padding,
            center_content: unified,
            block_gap: table_metrics.block_gap,
            border: Rgba {
                alpha: 96,
                ..reader_style.foreground
            },
            header_fill: Rgba {
                alpha: 22,
                ..reader_style.foreground
            },
        })
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "table spans are clamped to 64 and publication rows are bounded by input limits"
    )]
    fn adaptive_table_column_widths(
        &mut self,
        source: &dyn BookSource,
        grid_cells: &[(usize, usize, usize, usize, &TableCell)],
        inline_rasters: &[Vec<Option<RasterImage>>],
        column_count: usize,
        content_width: f32,
        reader_style: &ReaderStyle,
        table_metrics: ResolvedTableMetrics,
    ) -> (Vec<f32>, Vec<Option<PreparedText>>) {
        let equal_column_width = content_width / column_count as f32;
        let minimum_column_width = (reader_style.typography.font_size * 3.0)
            .min(equal_column_width)
            .max(1.0);
        let mut preferred_widths = vec![minimum_column_width; column_count];
        let mut minimum_widths = vec![minimum_column_width; column_count];
        let mut measured_cells = Vec::with_capacity(grid_cells.len());
        for ((_, _, column, column_span, cell), rasters) in grid_cells.iter().zip(inline_rasters) {
            let block = table_cell_text_block(cell);
            let block = resolve_text_block(&block, reader_style, TextContext::Table).into_owned();
            let unwrapped = self.shape_table_cell(
                &block,
                reader_style,
                16_384.0,
                8.0,
                rasters,
                self.deferred_images
                    .then_some((source, self.raster_generation)),
            );
            let inline_slack = reader_style.typography.font_size * table_metrics.font_scale * 0.5;
            let preferred = (unwrapped.layout.full_width().ceil()
                + table_metrics.cell_padding * 2.0
                + inline_slack)
                .clamp(minimum_column_width, content_width);
            let range = *column..(*column + *column_span);
            let text_minimum = if block
                .content
                .iter()
                .any(|inline| matches!(inline, Inline::Image(_)))
            {
                // Pictures scale to their eventual column. Their unwrapped
                // placeholder width must not crowd out unbreakable text.
                let mut text_only = block.clone();
                text_only
                    .content
                    .retain(|inline| !matches!(inline, Inline::Image(_)));
                self.shape_table_cell(
                    &text_only,
                    reader_style,
                    16_384.0,
                    8.0,
                    &[],
                    self.deferred_images
                        .then_some((source, self.raster_generation)),
                )
                .layout
                .calculate_content_widths()
                .min
            } else {
                unwrapped.layout.calculate_content_widths().min
            };
            // The shared three-em floor is not enough for an unbreakable word
            // (especially a bold header). Reserve its measured width and padding
            // before distributing the remaining space to wrapping prose.
            let minimum = (text_minimum.ceil() + table_metrics.cell_padding * 2.0 + inline_slack)
                .clamp(minimum_column_width, content_width);
            let current_minimum = minimum_widths[range.clone()].iter().sum::<f32>();
            if minimum > current_minimum {
                let addition = (minimum - current_minimum) / *column_span as f32;
                for width in &mut minimum_widths[range.clone()] {
                    *width += addition;
                }
            }
            let current = preferred_widths[range.clone()].iter().sum::<f32>();
            if preferred > current {
                let addition = (preferred - current) / *column_span as f32;
                for width in &mut preferred_widths[range] {
                    *width += addition;
                }
            }
            let reusable = table_shaping::reusable_measurement(&block, &unwrapped);
            measured_cells.push(reusable.then_some(unwrapped));
        }
        let baseline = fit_adaptive_column_widths(&preferred_widths, &minimum_widths, content_width);
        let widths = table_widths::optimize(
            &mut self.table_widths, grid_cells, &measured_cells, &baseline,
            &minimum_widths, &preferred_widths, content_width, reader_style, table_metrics.cell_padding,
        );
        (widths, measured_cells)
    }

    fn shape_text_with_min_width(
        &mut self,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        minimum_width: f32,
    ) -> PreparedText {
        self.shape_text_with_min_width_and_rasters(
            block,
            reader_style,
            content_width,
            minimum_width,
            &[],
        )
    }

    #[allow(clippy::too_many_lines)]
    fn shape_text_with_min_width_and_rasters(
        &mut self,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        minimum_width: f32,
        inline_rasters: &[Option<RasterImage>],
    ) -> PreparedText {
        self.shape_text_with_sources(
            block,
            reader_style,
            content_width,
            minimum_width,
            inline_rasters,
            Vec::new(),
            true,
            None,
            TextContext::Flow,
        )
    }

    fn shape_table_cell(
        &mut self,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        minimum_width: f32,
        inline_rasters: &[Option<RasterImage>],
        formula_context: Option<(&dyn BookSource, u64)>,
    ) -> PreparedText {
        if let Some(empty) =
            Self::empty_table_cell(block, reader_style, content_width, minimum_width)
        {
            return empty;
        }
        self.shape_text_with_sources(
            block,
            reader_style,
            content_width,
            minimum_width,
            inline_rasters,
            Vec::new(),
            reader_style.typesetting.mode != TypesettingMode::Unified,
            formula_context,
            TextContext::Table,
        )
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn shape_text_with_sources(
        &mut self,
        block: &TextBlock,
        reader_style: &ReaderStyle,
        content_width: f32,
        minimum_width: f32,
        inline_rasters: &[Option<RasterImage>],
        mut source_spans: Vec<TextSourceSpan>,
        optimize_line_breaks: bool,
        formula_context: Option<(&dyn BookSource, u64)>,
        context: TextContext,
    ) -> PreparedText {
        let normalized = list_markers::normalize(
            block, reader_style.typesetting.mode == TypesettingMode::Unified,
        );
        let block = normalized.as_ref();
        let image_text = reader_style.typesetting.mode == TypesettingMode::Unified
            && block.content.iter().any(|i| matches!(i,Inline::Image(r) if r.image.ocr_text.is_some()));
        let original_source_spans = if image_text { source_spans.clone() } else { Vec::new() };
        if image_text { source_spans = image_text::source_spans(block, &source_spans); }
        let (mut start_offset, mut available_width, first_line_indent) =
            resolve_text_measure(block, content_width, minimum_width);
        if reader_style.typesetting.mode == TypesettingMode::Book && context == TextContext::Flow {
            let [_, right, _, left] = decoration::insets(&block.style);
            start_offset += left;
            available_width = (available_width - left - right).max(minimum_width);
        }
        let sentence_reference = if block.style.sentence_indents
            && block.style.preserve_sentence_prefix
            && matches!(
                block.style.align,
                TextAlignment::Start | TextAlignment::Justify
            ) {
            let mut original = block.clone();
            original
                .content
                .retain(|inline| !matches!(inline, Inline::Break));
            original.style.sentence_indents = false;
            original.style.preserve_sentence_prefix = false;
            Some(self.shape_text_with_sources(
                &original,
                reader_style,
                content_width,
                minimum_width,
                inline_rasters,
                Vec::new(),
                optimize_line_breaks,
                formula_context,
                context,
            ))
        } else {
            None
        };
        let typography = &reader_style.typography;
        let (text, mut spans, inline_images, source_text_start, citations, ruby_specs, image_text_ranges,
        ) =
            prepare_inline_content(
                block,
                reader_style.foreground,
                typography,
                available_width,
                self.formula_fonts(),
                reader_style.focus_footnote_icons.then_some(context),
                reader_style.typesetting.mode == TypesettingMode::Unified,
                reader_style.typesetting.mode == TypesettingMode::Unified
                    || reader_style.website_icons,
                inline_rasters,
                &mut source_spans,
                formula_context,
            );
        let sentence_reference = sentence_reference.filter(|reference| {
            let end = text.find('\n').unwrap_or(text.len());
            !reference.hyphens.iter().any(|hyphen| {
                reference
                    .layout
                    .get(hyphen.line_index)
                    .is_some_and(|line| line.text_range().start < end)
            })
        });
        if reader_style.typesetting.mode == TypesettingMode::Unified {
            for span in &mut spans {
                span.style.paint = None;
                span.style.tracking = None;
            }
        }
        let font_stack = typography.block_stack(block, reader_style.writing_system);
        let mut ruby = Vec::new();
        for spec in &ruby_specs {
            let make_block = |runs: &[TextRun]| TextBlock {
                kind: TextBlockKind::Paragraph,
                content: runs.iter().cloned().map(Inline::Text).collect(),
                style: rebook_publication::BlockStyle {
                    line_height: 1.0,
                    align: TextAlignment::Start,
                    ..Default::default()
                },
                source: None,
            };
            let mut annotation_style = reader_style.clone();
            annotation_style.typography.minimum_font_size = 1.0;
            let mut annotation = self.shape_text_with_min_width(
                &make_block(&spec.run.annotation),
                &annotation_style,
                f32::MAX,
                1.0,
            );
            let base = self.shape_text_with_min_width(
                &make_block(&spec.run.base),
                reader_style,
                f32::MAX,
                1.0,
            );
            let base_width = base.layout.width();
            let annotation_width = annotation.layout.width();
            use rebook_publication::RubyAlign;
            let align = if reader_style.typesetting.mode == TypesettingMode::Book {
                spec.run
                    .base
                    .first()
                    .map_or(RubyAlign::default(), |r| r.style.ruby_align)
            } else {
                RubyAlign::Center
            };
            let count = annotation.text.graphemes(true).count();
            if annotation_width < base_width
                && count > 1
                && !annotation.text.is_ascii()
                && matches!(align, RubyAlign::Around | RubyAlign::Between)
            {
                let intervals = if align == RubyAlign::Around {
                    count
                } else {
                    count - 1
                };
                let extra = (base_width - annotation_width) / intervals as f32;
                let mut runs = spec.run.annotation.clone();
                for run in &mut runs {
                    let existing = authored_tracking(&run.style, typography.font_size);
                    run.style.tracking = Some(ImageLength::Pixels(existing + extra));
                }
                annotation = self.shape_text_with_min_width(
                    &make_block(&runs),
                    &annotation_style,
                    f32::MAX,
                    1.0,
                );
            }
            let width = base_width.max(annotation_width);
            let metrics = base.layout.get(0).map(|line| line.metrics());
            let gap = typography.font_size * 0.06;
            let offset_y = if spec.run.below {
                metrics.map_or(typography.font_size * 0.2, |m| {
                    m.content_block_max_coord - m.baseline
                }) + gap
            } else {
                -metrics.map_or(typography.font_size, |m| {
                    m.baseline - m.content_block_min_coord
                }) - annotation.layout.height()
                    - gap
            };
            let base_text = &text[spec.range.clone()];
            let count = base_text.graphemes(true).count().max(1);
            let spare = width - base_width;
            let (spacing, tail, inset) = match align {
                RubyAlign::Start => (0.0, spare, 0.0),
                RubyAlign::Between if count > 1 => (spare / (count - 1) as f32, 0.0, 0.0),
                RubyAlign::Around if !base_text.is_ascii() => {
                    let step = spare / count as f32;
                    (step, step, step / 2.0)
                }
                _ => (0.0, spare, spare / 2.0),
            };
            let placement = RubyPlacement {
                range: spec.range.clone(),
                align_start: align == RubyAlign::Start,
                layout: annotation.layout,
                offset_y,
                spacing,
                inset,
                tail,
                last: spec.range.start
                    + base_text
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(i, _)| i),
            };
            let shared = Arc::new(placement.clone());
            for span in spans.iter_mut().filter(|span| {
                span.range.start >= spec.range.start && span.range.end <= spec.range.end
            }) {
                span.ruby = Some(Arc::clone(&shared));
            }
            ruby.push(placement);
        }
        let marker_width = if matches!(block.kind, TextBlockKind::ListItem { .. }) {
            let marker_end = if reader_style.typesetting.mode == TypesettingMode::Unified {
                block
                    .style
                    .authored_list_marker
                    .map(|count| {
                        text.char_indices()
                            .nth(count as usize)
                            .map_or(text.len(), |(i, _)| i)
                    })
                    .unwrap_or(source_text_start)
            } else {
                source_text_start
            };
            self.measure_list_marker_width(&text[..marker_end], &font_stack, typography)
                + if block.style.authored_list_marker.is_some()
                    && reader_style.typesetting.mode == TypesettingMode::Unified
                {
                    inline_images
                        .iter()
                        .filter(|image| {
                            image.index < marker_end || marker_end == 0 && image.index == 0
                        })
                        .map(|image| image.width)
                        .sum::<f32>()
                } else {
                    0.0
                }
        } else {
            0.0
        };
        if context == TextContext::Flow
            && reader_style.typesetting.mode == TypesettingMode::Unified
            && list_markers::hanging_body(block)
        {
            // Keep the paragraph-derived body inset. Only the marker borrows
            // space from that inset; never consume the page's own margin.
            let slot = if marker_width > 0.0 { marker_width } else {
                self.measure_list_marker_width(&list_markers::visible_prefix(block), &font_stack, typography)
            };
            let inset = (slot - start_offset).max(0.0);
            start_offset += inset - marker_width;
            available_width = (available_width - inset + marker_width).max(minimum_width);
        }
        let floating = (context == TextContext::Flow
            && reader_style.typesetting.mode != TypesettingMode::Unified
            && block.kind == TextBlockKind::Paragraph
            && !block.style.sentence_indents
            && ruby.is_empty()
            && source_text_start == 0
            && spans.first().is_some_and(|span| span.style.drop_cap.is_some()))
            .then(|| self.shape_floating_initial(
                &text, &spans, &inline_images, &font_stack, typography, block,
                first_line_indent, available_width, reader_style.foreground,
            ))
            .flatten();
        let has_initial = floating.is_some();
        if !has_initial
            && let Some(first) = spans.first_mut()
            && let Some(initial) = first.style.drop_cap.take()
        {
            first.style.size_scale = initial.ordinary_scale;
        }
        let marker_width = block.style.floating_label.map_or(marker_width, |count| {
            let end = text.char_indices().nth(count as usize).map_or(text.len(), |(offset, _)| offset);
            self.measure_list_marker_width(&text[..end], &font_stack, typography)
        });
        let mut layout = floating.unwrap_or_else(|| self.build_text_layout_with_boundaries(
            &text,
            &spans,
            &inline_images,
            &font_stack,
            typography,
            block.style.line_height,
            reader_style.foreground,
            &[],
            &[],
            block.style.direction,
            if optimize_line_breaks {
                parley::OverflowWrap::Normal
            } else {
                parley::OverflowWrap::BreakWord
            },
        ));
        if !has_initial {
            self.apply_text_indents(&mut layout, block, marker_width, first_line_indent);
        }
        let should_optimize = !has_initial && optimize_line_breaks
            && reader_style.typesetting.line_break_strategy == LineBreakStrategy::Optimized
            && ruby.is_empty()
            && matches!(
                block.style.align,
                TextAlignment::Start | TextAlignment::Justify
            )
            && matches!(
                block.kind,
                TextBlockKind::Paragraph
                    | TextBlockKind::Blockquote
                    | TextBlockKind::Caption
                    | TextBlockKind::ListItem { .. }
                    | TextBlockKind::DefinitionDescription { .. }
            );
        let candidate_hyphens = if should_optimize {
            self.prepare_hyphen_candidates(
                &text,
                &spans,
                &inline_images,
                &font_stack,
                typography,
                block.style.line_height,
                reader_style.foreground,
            )
        } else {
            HashMap::new()
        };
        let hyphen_widths = candidate_hyphens
            .iter()
            .map(|(offset, glyph)| (*offset, glyph.width))
            .collect::<HashMap<_, _>>();
        let mut selected_hyphens = Vec::new();
        let continuation_indent = marker_width;
        let mut optimized = false;
        let mut shaping_breaks = Vec::new();
        let mut seen_breaks: Vec<Vec<usize>> = Vec::new();
        // Reshape at chosen discretionary breaks and remeasure before accepting
        // the paragraph. This preserves ligatures within each resulting line.
        if should_optimize {
            let analysis = linebreak::parley::ParagraphAnalysis::new(&text)
                .with_protected_prefix(source_text_start);
            for _ in 0..8 {
                let prepared = if text.contains('\n') {
                    linebreak::parley::plan_sentences(
                        &mut layout, &text, available_width, first_line_indent,
                        continuation_indent, typography.font_size, &hyphen_widths,
                        block.style.sentence_indents,
                        sentence_reference.as_ref().map(|r|(r.layout.as_ref(),r.text.as_ref())),
                        source_text_start,
                    )
                } else { linebreak::parley::plan_optimized_reusable(
                    &mut layout,
                    &text,
                    available_width,
                    first_line_indent,
                    continuation_indent,
                    typography.font_size,
                    &hyphen_widths,
                    &analysis,
                ) };
                let Some(prepared) = prepared else {
                    break;
                };
                let plan = &prepared.plan;
                let next_breaks: Vec<_> = plan.hyphen_offsets.iter().flatten().copied().collect();
                let covered = next_breaks.iter().all(|offset| shaping_breaks.binary_search(offset).is_ok());
                if next_breaks != shaping_breaks && !covered {
                    if seen_breaks.contains(&next_breaks) {
                        shaping_breaks.extend(next_breaks);
                        shaping_breaks.sort_unstable();
                        shaping_breaks.dedup();
                    } else {
                        seen_breaks.push(shaping_breaks);
                        shaping_breaks = next_breaks;
                    }
                    layout = self.build_text_layout_with_boundaries(
                        &text,
                        &spans,
                        &inline_images,
                        &font_stack,
                        typography,
                        block.style.line_height,
                        reader_style.foreground,
                        &[],
                        &shaping_breaks,
                        block.style.direction,
                        parley::OverflowWrap::Normal,
                    );
                    self.apply_text_indents(
                        &mut layout,
                        block,
                        marker_width,
                        first_line_indent);
                    let reusable = prepared.matches(&mut layout);
                    #[cfg(test)]
                    let reusable = reusable && !DISABLE_BREAK_PLAN_REUSE.with(|disabled| disabled.get());
                    if !reusable { continue; }
                }
                let adjusted = if let Some(adjusted) =
                    linebreak::parley::reuse_spacing(&layout, &text, &plan, available_width)
                {
                    adjusted
                } else {
                    let mut adjusted = self.build_text_layout_with_boundaries(
                        &text,
                        &spans,
                        &inline_images,
                        &font_stack,
                        typography,
                        block.style.line_height,
                        reader_style.foreground,
                        &plan.adjustments,
                        &shaping_breaks,
                        block.style.direction,
                        parley::OverflowWrap::Normal,
                    );
                    self.apply_text_indents(
                        &mut adjusted,
                        block,
                        marker_width,
                        first_line_indent);
                    if linebreak::parley::apply_breaks(
                        &mut adjusted,
                        &text,
                        &plan.lines,
                        available_width,
                    )
                    .is_none()
                    {
                        break;
                    }
                    adjusted
                };
                selected_hyphens = plan
                    .hyphen_offsets
                    .iter()
                    .enumerate()
                    .filter_map(|(line_index, offset)| {
                        let glyph = candidate_hyphens.get(offset.as_ref()?)?.clone();
                        Some(PreparedHyphen { line_index, glyph })
                    })
                    .collect();
                layout = adjusted;
                optimized = true;
                break;
            }
        }
        if !optimized && !shaping_breaks.is_empty() {
            // Non-convergence falls back without stale shaping fences, invented
            // hyphens, or modified source text.
            layout = self.build_text_layout(
                &text,
                &spans,
                &inline_images,
                &font_stack,
                typography,
                block.style.line_height,
                reader_style.foreground,
                &[],
                block.style.direction,
            );
            self.apply_text_indents(
                &mut layout,
                block,
                marker_width,
                first_line_indent);
        }
        if !optimized && !has_initial {
            break_text_lines(&mut layout, Some(available_width));
            linebreak::parley::repair_trailing_footnote_line(&mut layout, &text, available_width);
            if optimize_line_breaks
                && ruby.is_empty()
                && (block.style.align == TextAlignment::Justify || sentence_reference.is_some())
                && let Some(plan) = linebreak::parley::plan_wrapped_with_protected_prefix(
                    &mut layout,
                    &text,
                    available_width,
                    sentence_reference
                        .as_ref()
                        .map(|reference| (reference.layout.as_ref(), reference.text.as_ref())),
                    block.style.align == TextAlignment::Justify,
                    source_text_start,
                )
            {
                let adjusted =
                    linebreak::parley::reuse_spacing(&layout, &text, &plan, available_width)
                        .or_else(|| {
                            let mut adjusted = self.build_text_layout(
                                &text,
                                &spans,
                                &inline_images,
                                &font_stack,
                                typography,
                                block.style.line_height,
                                reader_style.foreground,
                                &plan.adjustments,
                                block.style.direction,
                            );
                            self.apply_text_indents(
                                &mut adjusted,
                                block,
                                marker_width,
                                first_line_indent,
                            );
                            linebreak::parley::apply_breaks(
                                &mut adjusted,
                                &text,
                                &plan.lines,
                                available_width,
                            )?;
                            Some(adjusted)
                        });
                if let Some(adjusted) = adjusted {
                    layout = adjusted;
                    optimized = true;
                }
            }
        }
        let mut missing_images = std::collections::HashSet::new();
        if image_text { for line in layout.lines() { for run in line.runs() {
            for cluster in run.clusters().filter(|c| c.glyphs().any(|g| g.id == 0)) {
                let range = cluster.text_range();
                for (index, span) in &image_text_ranges {
                    if span.start < range.end && span.end > range.start { missing_images.insert(*index); }
                }
            }
        } } }
        if !missing_images.is_empty() {
            let mut original = block.clone();
            for index in missing_images { if let Inline::Image(run) = &mut original.content[index] { run.image.ocr_text = None; } }
            return self.shape_text_with_sources(&original, reader_style, content_width, minimum_width,
                inline_rasters, original_source_spans, optimize_line_breaks, formula_context, context,
            );
        }
        let alignment = table_shaping::resolved_text_alignment(&layout, block, optimized);
        layout.align(alignment, AlignmentOptions::default());
        if !ruby.is_empty() {
            layout.reserve_text_paint_bounds(
                &ruby
                    .iter()
                    .map(|r| (r.range.clone(), r.offset_y, r.layout.height()))
                    .collect::<Vec<_>>(),
            );
        }
        PreparedText {
            source_spans: if source_spans.is_empty() {
                empty_text_source_spans()
            } else {
                source_spans.into()
            },
            ruby: ruby.into(),
            citations: citations.into(),
            lines: 0..layout.len(),
            layout: Arc::new(layout),
            text: text.into(),
            source_text_start,
            start_offset,
            available_width,
            inline_images: inline_images
                .into_iter()
                .map(|image| InlineImage {
                    formula_presentation: image.formula_presentation,
                    id: image.id,
                    image: image.image,
                    width: image.width,
                    height: image.height,
                    offset_y: 0.0,
                })
                .collect::<Vec<_>>()
                .into(),
            hyphens: selected_hyphens.into(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_hyphen_candidates(
        &mut self,
        text: &str,
        spans: &[StyledRange],
        inline_images: &[PreparedInlineImage],
        font_stack: &str,
        typography: &ReaderTypography,
        line_height: f32,
        foreground: Rgba,
    ) -> HashMap<usize, PreparedHyphenGlyph> {
        let _timing = timing::stage(timing::TimingStage::Hyphenation);
        let hyphenation_spans = spans
            .iter()
            .filter(|span| !span.range.is_empty())
            .map(|span| linebreak::hyphenation::HyphenationSpan {
                range: span.range.clone(),
                language: span.style.language,
                mode: span.style.hyphenation,
                suppress: span.hyphenation_suppressed,
            })
            .collect::<Vec<_>>();
        let blockers = inline_images
            .iter()
            .map(|image| image.index)
            .collect::<Vec<_>>();
        let mut opportunities = linebreak::hyphenation::break_opportunities(
            text,
            &hyphenation_spans,
            &self.publication_languages,
            &blockers,
        )
        .into_iter()
        .collect::<Vec<_>>();
        opportunities.sort_unstable();

        let hyphen_text: Arc<str> = Arc::from("\u{2010}");
        let mut style_cache = Vec::<(TextStyle, PreparedHyphenGlyph)>::new();
        let mut prepared = HashMap::new();
        for offset in opportunities {
            let Some(style) = spans
                .iter()
                .find(|span| {
                    span.range.start < offset
                        && offset <= span.range.end
                        && !span.hyphenation_suppressed
                })
                .map(|span| span.style)
            else {
                continue;
            };
            if let Some((_, glyph)) = style_cache.iter().find(|(cached, _)| *cached == style) {
                prepared.insert(offset, glyph.clone());
                continue;
            }
            if let Some(glyph) =
                self.hyphen_glyphs
                    .get(style, font_stack, typography, line_height, foreground)
            {
                style_cache.push((style, glyph.clone()));
                prepared.insert(offset, glyph);
                continue;
            }
            let hyphen_span = StyledRange {
                ruby: None,
                range: 0..hyphen_text.len(),
                style,
                footnote_reference_group: 0,
                hyphenation_suppressed: true,
            };
            let mut layout = self.build_text_layout(
                &hyphen_text,
                std::slice::from_ref(&hyphen_span),
                &[],
                font_stack,
                typography,
                line_height,
                foreground,
                &[],
                rebook_publication::TextDirection::Auto,
            );
            break_text_lines(&mut layout, None);
            let Some(line) = layout.get(0) else {
                continue;
            };
            let width = positioned_line_content_end(line);
            if !width.is_finite() || width <= 0.0 {
                continue;
            }
            let glyph = PreparedHyphenGlyph {
                layout: Arc::new(layout),
                text: Arc::clone(&hyphen_text),
                width,
            };
            self.hyphen_glyphs.insert(
                style,
                font_stack,
                typography,
                line_height,
                foreground,
                glyph.clone(),
            );
            style_cache.push((style, glyph.clone()));
            prepared.insert(offset, glyph);
        }
        prepared
    }

    #[allow(clippy::too_many_arguments)]
    fn build_text_layout(
        &mut self,
        text: &str,
        spans: &[StyledRange],
        inline_images: &[PreparedInlineImage],
        font_stack: &str,
        typography: &ReaderTypography,
        line_height: f32,
        foreground: Rgba,
        spacing: &[linebreak::parley::SpacingAdjustment],
        direction: rebook_publication::TextDirection,
    ) -> Layout<TextBrush> {
        self.build_text_layout_with_boundaries(
            text,
            spans,
            inline_images,
            font_stack,
            typography,
            line_height,
            foreground,
            spacing,
            &[],
            direction,
            parley::OverflowWrap::Normal,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_text_layout_with_boundaries(
        &mut self,
        text: &str,
        spans: &[StyledRange],
        inline_images: &[PreparedInlineImage],
        font_stack: &str,
        typography: &ReaderTypography,
        line_height: f32,
        foreground: Rgba,
        spacing: &[linebreak::parley::SpacingAdjustment],
        shaping_breaks: &[usize],
        direction: rebook_publication::TextDirection,
        overflow_wrap: parley::OverflowWrap,
    ) -> Layout<TextBrush> {
        let mut layout = self.build_text_layout_raw(
            text,
            spans,
            inline_images,
            font_stack,
            typography,
            line_height,
            foreground,
            spacing,
            shaping_breaks,
            &[],
            direction,
            overflow_wrap,
        );
        if note_spacing::needs_measurement(text, spans) {
            break_text_lines(&mut layout, None);
            let optical = note_spacing::measure(&layout, text, spans, typography.font_size);
            if !optical.is_empty() {
                layout = self.build_text_layout_raw(
                    text,
                    spans,
                    inline_images,
                    font_stack,
                    typography,
                    line_height,
                    foreground,
                    spacing,
                    shaping_breaks,
                    &optical,
                    direction,
                    overflow_wrap,
                );
            }
        }
        layout
    }

    #[allow(clippy::too_many_arguments)]
    fn build_text_layout_raw(
        &mut self,
        text: &str,
        spans: &[StyledRange],
        inline_images: &[PreparedInlineImage],
        font_stack: &str,
        typography: &ReaderTypography,
        line_height: f32,
        foreground: Rgba,
        spacing: &[linebreak::parley::SpacingAdjustment],
        shaping_breaks: &[usize],
        optical: &[linebreak::parley::SpacingAdjustment],
        direction: rebook_publication::TextDirection,
        overflow_wrap: parley::OverflowWrap,
    ) -> Layout<TextBrush> {
        let ranges = rtl_translation_ranges(direction, spans);
        let Some(translation) = ranges.first() else {
            return self
                .build_text_layout_paragraph(
                    text,
                    spans,
                    inline_images,
                    font_stack,
                    typography,
                    line_height,
                    foreground,
                    spacing,
                    shaping_breaks,
                    optical,
                    direction,
                    overflow_wrap,
                )
                .into();
        };
        let mut boundaries = vec![0, translation.start, text.len()];
        boundaries.dedup();
        let mut parts = Vec::new();
        for range in boundaries.windows(2).map(|w| w[0]..w[1]) {
            let part_spans = spans
                .iter()
                .filter_map(|span| {
                    let start = span.range.start.max(range.start);
                    let end = span.range.end.min(range.end);
                    (start < end).then(|| {
                        let mut span = span.clone();
                        span.range = start - range.start..end - range.start;
                        span
                    })
                })
                .collect::<Vec<_>>();
            let images = inline_images
                .iter()
                .filter(|image| {
                    range.contains(&image.index)
                        || (range.end == text.len() && image.index == text.len())
                })
                .map(|image| {
                    let mut image = image.clone();
                    image.index -= range.start;
                    image
                })
                .collect::<Vec<_>>();
            let translated = range.start >= translation.start;
            let part_direction = if translated {
                rebook_publication::TextDirection::Ltr
            } else {
                direction
            };
            let clip = |adjustments: &[linebreak::SpacingAdjustment]| {
                adjustments
                    .iter()
                    .filter_map(|a| {
                        let start = a.range.start.max(range.start);
                        let end = a.range.end.min(range.end);
                        (start < end).then(|| linebreak::SpacingAdjustment {
                            range: start - range.start..end - range.start,
                            amount: a.amount,
                        })
                    })
                    .collect::<Vec<_>>()
            };
            let part_spacing = clip(spacing);
            let part_optical = clip(optical);
            let part_breaks = shaping_breaks
                .iter()
                .filter(|offset| range.contains(offset))
                .map(|offset| offset - range.start)
                .collect::<Vec<_>>();
            let layout = self.build_text_layout_paragraph(
                &text[range.clone()],
                &part_spans,
                &images,
                font_stack,
                typography,
                line_height,
                foreground,
                &part_spacing,
                &part_breaks,
                &part_optical,
                part_direction,
                overflow_wrap,
            );
            parts.push((
                layout,
                range.start,
                translated,
                range.end < text.len() && text[..range.end].ends_with('\n'),
            ));
        }
        Layout::paragraphs(parts)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_text_layout_paragraph(
        &mut self,
        text: &str,
        spans: &[StyledRange],
        inline_images: &[PreparedInlineImage],
        font_stack: &str,
        typography: &ReaderTypography,
        line_height: f32,
        foreground: Rgba,
        spacing: &[linebreak::parley::SpacingAdjustment],
        shaping_breaks: &[usize],
        optical: &[linebreak::parley::SpacingAdjustment],
        direction: rebook_publication::TextDirection,
        overflow_wrap: parley::OverflowWrap,
    ) -> parley::Layout<TextBrush> {
        let _timing = timing::stage(timing::TimingStage::GlyphShape);
        let mut builder =
            self.layout_context
                .ranged_builder(&mut self.font_context, text, 1.0, false);
        builder.set_base_direction(match direction {
            rebook_publication::TextDirection::Auto => parley::BaseDirection::Auto,
            rebook_publication::TextDirection::Ltr => parley::BaseDirection::Ltr,
            rebook_publication::TextDirection::Rtl => parley::BaseDirection::Rtl,
        });
        builder.push_default(StyleProperty::FontFamily(FontFamily::from(font_stack)));
        builder.push_default(StyleProperty::FontSize(typography.font_size));
        builder.push_default(StyleProperty::OverflowWrap(overflow_wrap));
        if self.fixed_box.is_some_and(|b| b.nowrap) {
            builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap));
        }
        let default_variations = optical_size_variations(typography.font_size);
        builder.push_default(StyleProperty::FontVariations(FontVariations::from(
            &default_variations,
        )));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(f32::from(
            typography.font_weight,
        ))));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            line_height,
        )));
        let default_brush = TextBrush::new(foreground, false, TextBaseline::Normal, 0, None);
        builder.push_default(StyleProperty::Brush(default_brush));

        if font_stack == typography.default_stack_for(WritingSystem::Cjk) {
            let western_ranges = western_font_ranges(text);
            if !western_ranges.is_empty() {
                let western_stack = typography.cjk_western_override_stack();
                for range in western_ranges {
                    builder.push(
                        StyleProperty::FontFamily(FontFamily::from(western_stack.as_str())),
                        range,
                    );
                }
            }
        }

        // Apply tracking to typographic units without inserting characters.
        // The final grapheme has no following gap. Ruby still reserves its full advance.
        let terminal = if spans.iter().any(|s| s.style.tracking.is_some()) {
            text.grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            text.len()
        };
        let tracking_at = |at| {
            spans
                .iter()
                .find(|span| span.range.contains(&at))
                .map_or(0.0, |span| {
                    let tracking = if at < terminal {
                        authored_tracking(&span.style, typography.font_size)
                    } else {
                        0.0
                    };
                    tracking
                        + span.ruby.as_ref().map_or(0.0, |ruby| {
                            if at >= ruby.last {
                                ruby.tail
                            } else {
                                ruby.spacing
                            }
                        })
                })
        };
        for span in spans {
            let reserve = span.ruby.as_ref().map_or(0.0, |ruby| ruby.spacing);
            if span.ruby.is_some() {
                builder.push(
                    StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap),
                    span.range.clone(),
                );
                if reserve > 0.0 {
                    builder.push(StyleProperty::LetterSpacing(reserve), span.range.clone());
                }
            }
            let tracking = authored_tracking(&span.style, typography.font_size);
            if tracking != 0.0 && span.range.start < terminal {
                builder.push(
                    StyleProperty::LetterSpacing(tracking + reserve),
                    span.range.start..span.range.end.min(terminal),
                );
            }
            let size = if span.style.inline_citation != 0
                || span.footnote_reference_group & 0x2000_0000 != 0
            {
                // Numbered reference icons follow the compact 8–12px footnote
                // icon scale rather than the minimum body-text size.
                (typography.font_size * span.style.size_scale).clamp(8.0, 12.0)
            } else if self.fixed_box.is_some() {
                // A scaled author frame can intentionally use very large type.
                (typography.font_size * span.style.size_scale).clamp(0.01, 16384.)
            } else {
                let max_scale = if span.style.drop_cap.is_some() { 6.0 } else { 3.0 };
                (typography.font_size * span.style.size_scale.clamp(0.5, max_scale))
                    .max(typography.minimum_font_size)
            };
            if let Some(ruby) = &span.ruby
                && ruby.tail != ruby.spacing
                && span.range.end > ruby.last
            {
                let start = ruby.last.max(span.range.start);
                builder.push(
                    StyleProperty::LetterSpacing(tracking_at(start)),
                    start..span.range.end,
                );
            }
            builder.push(StyleProperty::FontSize(size), span.range.clone());
            let variations = optical_size_variations(size);
            builder.push(
                StyleProperty::FontVariations(FontVariations::from(&variations)),
                span.range.clone(),
            );
            builder.push(
                StyleProperty::Brush(TextBrush {
                    paint: span.style.paint,
                    strikethrough: span.style.strikethrough,
                    ruby_inset: span.ruby.as_ref().map_or(0.0, |ruby| ruby.inset),
                    ..TextBrush::new(
                        span.style.color,
                        span.style.underline,
                        span.style.baseline,
                        span.footnote_reference_group,
                        span.style.media_reference,
                    )
                }),
                span.range.clone(),
            );
            if span.style.bold {
                builder.push(
                    StyleProperty::FontWeight(FontWeight::new(
                        f32::from(typography.font_weight).max(FontWeight::BOLD.value()),
                    )),
                    span.range.clone(),
                );
            }
            if span.style.italic {
                builder.push(
                    StyleProperty::FontStyle(FontStyle::Italic),
                    span.range.clone(),
                );
            }
            if span.style.underline {
                builder.push(StyleProperty::Underline(true), span.range.clone());
            }
        }

        for adjustment in spacing {
            builder.push(
                StyleProperty::LetterSpacing(
                    adjustment.amount + tracking_at(adjustment.range.start),
                ),
                adjustment.range.clone(),
            );
        }
        // Website placeholders hide a digit whose advance may be narrower than
        // the painted globe. Reserve the icon and optical padding in shaping,
        // so line breaking, popup SVGs and retained rendering agree. Restrict
        // this to the first scalar: the remaining source-offset word joiners
        // must keep their zero advance.
        for span in spans.iter().filter(|span| {
            span.footnote_reference_group & 0x4000_0000 != 0
                && span.footnote_reference_group & 0xa000_0000 == 0
        }) {
            if let Some(first) = text[span.range.clone()].chars().next() {
                let size = (typography.font_size * span.style.size_scale.clamp(0.5, 3.0))
                    .max(typography.minimum_font_size);
                let adjustment = spacing
                    .iter()
                    .find(|item| item.range.contains(&span.range.start))
                    .map_or(0.0, |item| item.amount);
                builder.push(
                    StyleProperty::LetterSpacing(
                        adjustment
                            + tracking_at(span.range.start)
                            + (size * 0.78).clamp(8.0, 12.0)
                            + size * 0.16,
                    ),
                    span.range.start..span.range.start + first.len_utf8(),
                );
            }
        }
        // Optical separation before numbered notes, without adding source text
        // or a new break opportunity. Include it in every shaping pass so the
        // line breaker and hit geometry see the same advance as the renderer.
        for span in spans
            .iter()
            .filter(|span| span.footnote_reference_group & 0x2000_0000 != 0)
        {
            if let Some((start, previous)) = text[..span.range.start].char_indices().next_back()
                && !previous.is_whitespace()
            {
                let adjustment = spacing
                    .iter()
                    .find(|item| item.range.contains(&start))
                    .map_or(0.0, |item| item.amount);
                builder.push(
                    StyleProperty::LetterSpacing(
                        adjustment + tracking_at(start) + typography.font_size * 0.12,
                    ),
                    start..span.range.start,
                );
            }
        }
        for item in optical {
            let base = spacing
                .iter()
                .find(|entry| entry.range.contains(&item.range.start))
                .map_or(0.0, |entry| entry.amount);
            let leading = spans.iter().any(|span| {
                span.footnote_reference_group & 0x2000_0000 != 0
                    && span.range.start == item.range.end
            });
            builder.push(
                StyleProperty::LetterSpacing(
                    base + item.amount
                        + tracking_at(item.range.start)
                        + if leading {
                            typography.font_size * 0.12
                        } else {
                            0.0
                        },
                ),
                item.range.clone(),
            );
        }
        for image in inline_images {
            builder.push_inline_box(ParleyInlineBox {
                id: image.id,
                kind: InlineBoxKind::InFlow,
                index: image.index,
                width: image.width,
                height: image.height,
                baseline: Some(image.box_height - image.offset_y),
                vertical_align: parley::VerticalAlign::BASELINE,
            });
        }
        // Parley out-of-flow boxes split shaping runs but consume neither
        // text offsets, line width, height, nor forced-break cluster counts.
        // They are internal shaping fences, never actual rendered images.
        for (index, offset) in shaping_breaks.iter().copied().enumerate() {
            if offset > 0 && offset < text.len() && text.is_char_boundary(offset) {
                builder.push_inline_box(ParleyInlineBox {
                    id: u64::MAX - index as u64,
                    kind: InlineBoxKind::OutOfFlow,
                    index: offset,
                    width: 0.0,
                    height: 0.0,
                    baseline: None,
                    vertical_align: parley::VerticalAlign::BASELINE,
                });
            }
        }
        builder.build(text)
    }

    fn apply_text_indents(
        &mut self,
        layout: &mut Layout<TextBrush>,
        block: &TextBlock,
        marker_width: f32,
        first_line_indent: f32,
    ) {
        if first_line_indent.abs() > f32::EPSILON {
            layout.set_text_indent(
                first_line_indent,
                IndentOptions {
                    each_line: block.style.sentence_indents,
                    ..IndentOptions::default()
                },
            );
        }
        if marker_width > 0.0 {
            if block.style.floating_label.is_some() {
                layout.set_text_indent(marker_width, IndentOptions { hanging: true, ..Default::default() });
            } else {
                apply_list_hanging_indent(layout, block.kind, marker_width);
            }
        }
    }

    fn list_body_insets(
        &mut self,
        blocks: &[&Block],
        groups: &[Range<usize>],
        style: &ReaderStyle,
    ) -> Vec<f32> {
        if groups.is_empty() { return Vec::new(); }
        let stack = style.typography.default_stack_for(style.writing_system);
        let mut widths = HashMap::new();
        let mut insets = vec![0.0_f32; blocks.len()];
        // Only the current layout fragment is measured. A wide number reserves
        // space inside the text column for its entire list, never in page margins.
        for group in groups {
            let mut extra = 0.0_f32;
            for block in &blocks[group.clone()] {
                let Block::Text(text) = block else { continue; };
                if !list_markers::hanging_body(text) { continue; }
                let prefix = list_markers::visible_prefix(text);
                let width = *widths.entry(prefix).or_insert_with_key(|prefix| {
                    self.measure_list_marker_width(prefix, &stack, &style.typography)
                });
                extra = extra.max(width - style.typography.font_size * list_markers::body_indent_em(text, style));
            }
            insets[group.clone()].fill(extra);
        }
        insets
    }

    fn measure_list_marker_width(
        &mut self,
        marker: &str,
        font_stack: &str,
        typography: &ReaderTypography,
    ) -> f32 {
        if marker.is_empty() {
            return 0.0;
        }
        let mut builder =
            self.layout_context
                .ranged_builder(&mut self.font_context, marker, 1.0, false);
        builder.push_default(StyleProperty::FontFamily(FontFamily::from(font_stack)));
        builder.push_default(StyleProperty::FontSize(typography.font_size));
        let variations = optical_size_variations(typography.font_size);
        builder.push_default(StyleProperty::FontVariations(FontVariations::from(
            &variations,
        )));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(f32::from(
            typography.font_weight,
        ))));
        let mut layout: Layout<TextBrush> = builder.build(marker).into();
        break_text_lines(&mut layout, None);
        layout.full_width()
    }

    fn shape_fixed_page_replacement(
        &mut self,
        request: &FixedPageReplacementRequest,
        reader_style: &ReaderStyle,
    ) -> PreparedText {
        let mut style = reader_style.clone();
        let initial = style.typography.font_size.clamp(5., 14.);
        let width = (request.rect.width - 3.).max(2.);
        let height = (request.rect.height - 3.).max(2.);
        fixed::fit_text(&request.text, initial, 5., |text, size| {
            style.typography.font_size = size;
            style.typography.minimum_font_size = size.min(5.);
            let block = fixed_page_replacement_block(text, request.source.clone());
            let prepared = self.shape_text_with_min_width(&block, &style, width, 2.);
            let ratio = (height / prepared_text_height(&prepared).max(0.01))
                .min(width / prepared.layout.full_width().max(0.01));
            (prepared, ratio)
        })
        .0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextContext {
    Flow,
    Table,
}

#[derive(Clone, Copy)]
struct ResolvedTableMetrics {
    font_scale: f32,
    line_height: f32,
    cell_padding: f32,
    block_gap: f32,
}

fn resolve_table_metrics(reader_style: &ReaderStyle) -> ResolvedTableMetrics {
    if reader_style.typesetting.mode == TypesettingMode::Unified {
        ResolvedTableMetrics {
            font_scale: reader_style.typesetting.table_font_scale,
            line_height: reader_style.typesetting.table_line_height,
            cell_padding: reader_style.typography.font_size
                * reader_style.typesetting.table_cell_padding_em,
            block_gap: reader_style.typography.font_size * 0.7,
        }
    } else {
        ResolvedTableMetrics {
            font_scale: 1.0,
            line_height: 1.3,
            cell_padding: 6.0,
            block_gap: TABLE_BLOCK_GAP,
        }
    }
}

fn table_cell_text_block(cell: &TableCell) -> TextBlock {
    let mut block = cell.text.clone();
    // Caption is a title-row role, not a decoration while it stays in the grid.
    if block.kind == TextBlockKind::Caption {
        block.kind = TextBlockKind::Paragraph;
    }
    block.style.align = cell.authored_alignment.unwrap_or(TextAlignment::Center);
    if cell.header {
        for inline in &mut block.content {
            if let Inline::Text(run) = inline {
                run.style.bold = true;
            }
        }
    }
    block
}

fn centered_table_offset(unified: bool, available_width: f32, column_widths: &[f32]) -> f32 {
    if unified {
        ((available_width - column_widths.iter().sum::<f32>()) / 2.0).max(0.0)
    } else {
        0.0
    }
}

fn unified_body_line_height(system: WritingSystem) -> f32 {
    match system {
        WritingSystem::Cjk => 1.7,
        WritingSystem::Latin => 1.4,
        WritingSystem::Other | WritingSystem::Unknown => 1.5,
    }
}

const UNIFIED_HEADING_LINE_HEIGHT: f32 = 1.3;

fn unified_heading_line_height(block: &TextBlock, fallback: WritingSystem) -> f32 {
    // Inline annotations, raised glyphs and objects can extend above the
    // normal text line. Keep the existing leading for those titles.
    if block.content.iter().any(|inline| match inline {
        Inline::Text(run) => run.style.baseline != TextBaseline::Normal,
        Inline::Break => false,
        _ => true,
    }) {
        return UNIFIED_HEADING_LINE_HEIGHT;
    }

    let mut system = None;
    for ch in block
        .content
        .iter()
        .flat_map(Inline::text_runs)
        .flat_map(|run| run.text.chars())
    {
        match ch.script() {
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo => {
                system = Some(WritingSystem::Cjk);
            }
            Script::Latin => {
                system.get_or_insert(WritingSystem::Latin);
            }
            Script::Common | Script::Inherited | Script::Unknown => {}
            _ if ch.is_alphabetic() => return UNIFIED_HEADING_LINE_HEIGHT,
            _ => {}
        }
    }
    match system.unwrap_or(fallback) {
        WritingSystem::Latin => 1.15,
        WritingSystem::Cjk => 1.20,
        WritingSystem::Other | WritingSystem::Unknown => UNIFIED_HEADING_LINE_HEIGHT,
    }
}

fn resolve_text_block<'a>(
    block: &'a TextBlock,
    reader_style: &ReaderStyle,
    context: TextContext,
) -> Cow<'a, TextBlock> {
    resolve_text_block_with_caption_emphasis(block, reader_style, context, None)
}

fn resolve_text_block_with_caption_emphasis<'a>(
    block: &'a TextBlock,
    reader_style: &ReaderStyle,
    context: TextContext,
    preserve_caption_bold: Option<bool>,
) -> Cow<'a, TextBlock> {
    if reader_style.typesetting.mode != TypesettingMode::Unified {
        let generated = block
            .content
            .iter()
            .any(|i| matches!(i,Inline::Math(m) if m.original.is_some()));
        if block.style.hard_break_after || generated || reader_style.website_icons {
            let mut resolved = block.clone();
            if generated {
                resolved.content = resolved
                    .content
                    .into_iter()
                    .flat_map(|i| match i {
                        Inline::Math(MathRun {
                            original: Some(runs),
                            ..
                        }) => runs.into_iter().map(Inline::Text).collect(),
                        other => vec![other],
                    })
                    .collect();
            }
            if block.style.hard_break_after {
                resolved.style.margin_after +=
                    reader_style.typography.font_size * resolved.style.line_height.max(1.0);
            }
            if reader_style.website_icons {
                web_links::detect(&mut resolved.content);
            }
            return Cow::Owned(resolved);
        }
        return Cow::Borrowed(block);
    }

    let preserve_caption_bold = block.kind == TextBlockKind::Caption
        && preserve_caption_bold
            .unwrap_or_else(|| {
                !block.style.sentence_indents
                    && caption_labels::preserve_single_bold(&block.content)
            });
    let body_runs: Vec<_> = block.content.iter().flat_map(Inline::text_runs)
        .filter(|run| {
            !run.text.trim().is_empty()
            && run.style.inline_role == InlineRole::Normal
            && run.style.link_role == LinkRole::Normal
        }).collect();
    let body_paragraph = context == TextContext::Flow && block.kind == TextBlockKind::Paragraph;
    let uniform_italic = body_paragraph && !body_runs.is_empty()
        && body_runs.iter().all(|run| {
            run.style.italic
            && run.link.is_none()
            && !run.style.emphasis && !run.style.alternate_voice && !run.style.citation
        });
    let mut resolved = block.clone();
    if block.kind.is_heading() {
        for inline in &mut resolved.content {
            if matches!(inline, Inline::Image(run) if run.presentation && run.image.alt.trim().is_empty()
                && matches!(run.image.style.height, Some(rebook_publication::ImageLength::Pixels(h)) if h > 0.0 && h <= 4.0)
                && matches!(run.image.style.width, Some(rebook_publication::ImageLength::Fraction(w)) if w >= 0.1))
            {
                // Preserve the image's one source character without drawing a
                // publisher's decorative rule in unified headings.
                *inline = Inline::Text(TextRun {
                    text: "\u{2060}".into(),
                    style: Default::default(),
                    link: None,
                });
            }
        }
    }
    headings::normalize_internal(&mut resolved);
    let generated_display = matches!(block.content.as_slice(),[Inline::Math(run)] if run.original.is_some() && run.display);
    let typography = &reader_style.typography;
    let profile = &reader_style.typesetting;
    let base_size = typography.font_size;
    let display_system = text_display_writing_system(block, reader_style.writing_system);
    let body_line_height = unified_body_line_height(display_system);
    let (scale, line_height, margin_after) = match context {
        TextContext::Table => (profile.table_font_scale, profile.table_line_height, 0.0),
        TextContext::Flow => match block.kind {
            TextBlockKind::Heading(level) => (
                unified_heading_scale(profile.heading_scale, level),
                UNIFIED_HEADING_LINE_HEIGHT,
                base_size * profile.heading_body_gap_em,
            ),
            TextBlockKind::HeadingOrdinal(level) => (
                unified_heading_scale(profile.heading_scale, level),
                1.15,
                base_size * 0.25,
            ),
            TextBlockKind::Caption => (profile.caption_font_scale, 1.4, 0.0),
            TextBlockKind::Preformatted => (0.9, 1.45, base_size * profile.paragraph_gap_em),
            TextBlockKind::Blockquote => {
                (0.95, body_line_height, base_size * profile.paragraph_gap_em)
            }
            TextBlockKind::QuoteAttribution => (0.88, 1.4, 0.0),
            TextBlockKind::Paragraph
            | TextBlockKind::FootnoteDefinition
            | TextBlockKind::ListItem { .. }
            | TextBlockKind::DefinitionDescription { .. } => {
                (1.0, body_line_height, base_size * profile.paragraph_gap_em)
            }
            TextBlockKind::DefinitionTerm { .. } => (
                1.0,
                body_line_height,
                base_size * profile.paragraph_gap_em.min(0.25),
            ),
        },
    };
    let margin_after = margin_after
        + if block.style.hard_break_after {
            base_size * line_height
        } else {
            0.0
        };

    if context == TextContext::Flow {
        let prose = matches!(
            block.kind,
            TextBlockKind::Paragraph | TextBlockKind::Blockquote
        );
        let copyright_heading = block.kind.is_heading()
            && block.style.authored_alignment == Some(TextAlignment::Center)
            && matches!(block.content.iter().flat_map(Inline::text_runs)
                .flat_map(|run| run.text.chars()).filter(|ch| !ch.is_whitespace())
                .flat_map(char::to_lowercase).collect::<String>().as_str(),
                "版权信息" | "copyright" | "copyrightinformation");
        resolved.style.align = if copyright_heading {
            TextAlignment::Center
        } else if block.style.paragraph_group.is_some()
            && let Some(alignment @ (TextAlignment::Center | TextAlignment::End)) = block.style.authored_alignment
        {
            alignment
        } else if block.kind == TextBlockKind::Blockquote
            && let Some(alignment) = block.style.semantic_alignment
        {
            if alignment == TextAlignment::Start {
                TextAlignment::Justify
            } else {
                alignment
            }
        } else if prose
            && let Some(authored_alignment) = block.style.authored_alignment
            && authored_alignment != TextAlignment::Start
        {
            authored_alignment
        } else if prose
            || matches!(block.kind, TextBlockKind::ListItem { .. })
                && text_block_supports_space_justification(block)
        {
            TextAlignment::Justify
        } else {
            TextAlignment::Start
        };
    }
    resolved.style.margin_before = 0.0;
    resolved.style.margin_after = margin_after;
    resolved.style.indent = if context == TextContext::Flow {
        match block.kind {
            TextBlockKind::Paragraph => base_size * paragraph_indent_em(profile, display_system),
            TextBlockKind::Blockquote
                if matches!(
                    resolved.style.align,
                    TextAlignment::Center | TextAlignment::End
                ) =>
            {
                0.0
            }
            // Translation keeps the authored decision to indent; only its
            // magnitude follows the displayed language, like the quote inset.
            TextBlockKind::Blockquote if block.style.indent > f32::EPSILON => {
                base_size * paragraph_indent_em(profile, display_system)
            }
            TextBlockKind::Blockquote => 0.0,
            _ => 0.0,
        }
    } else {
        0.0
    };
    // The title's internal leading and authored gaps after the title are independent.
    resolved.style.line_height =
        if context == TextContext::Flow && matches!(block.kind, TextBlockKind::Heading(_)) {
            unified_heading_line_height(&resolved, display_system)
        } else {
            line_height
        };
    if block.style.paragraph_group.is_some()
        && matches!(resolved.style.align, TextAlignment::Center | TextAlignment::End)
    {
        resolved.style.indent = 0.0;
    }
    match context {
        TextContext::Table => {
            resolved.style.margin_start = 0.0;
            resolved.style.margin_start_fraction = 0.0;
        }
        TextContext::Flow => match block.kind {
            TextBlockKind::Caption => {
                resolved.style.align =
                    caption_authored_alignment(block, false).unwrap_or(TextAlignment::Center);
                resolved.style.margin_start = 0.0;
                resolved.style.margin_start_fraction = 0.0;
            }
            TextBlockKind::ListItem { depth, .. } => {
                resolved.style.margin_start = if list_markers::hanging_body(block) {
                    base_size * list_markers::body_indent_em(block, reader_style)
                } else {
                    base_size * profile.list_indent_em * (f32::from(depth) + 1.0)
                };
                resolved.style.margin_start_fraction = 0.0;
            }
            TextBlockKind::DefinitionTerm { depth } => {
                resolved.style.margin_start = base_size * profile.list_indent_em * f32::from(depth);
                resolved.style.margin_start_fraction = 0.0;
            }
            TextBlockKind::DefinitionDescription { depth } => {
                resolved.style.margin_start =
                    base_size * profile.list_indent_em * (f32::from(depth) + 1.0);
                resolved.style.margin_start_fraction = 0.0;
            }
            TextBlockKind::Blockquote => {
                resolved.style.margin_start = 0.0;
                resolved.style.margin_start_fraction = 0.0;
            }
            TextBlockKind::QuoteAttribution => {
                resolved.style.align = if block.style.paragraph_group.is_some() {
                    block.style.authored_alignment.filter(|a| matches!(a, TextAlignment::Center | TextAlignment::End))
                        .unwrap_or(TextAlignment::End)
                } else { TextAlignment::End };
                resolved.style.margin_start = 0.0;
                resolved.style.margin_start_fraction = 0.0;
            }
            _ => {
                resolved.style.margin_start = 0.0;
                resolved.style.margin_start_fraction = 0.0;
            }
        },
    }

    for inline in &mut resolved.content {
        match inline {
            Inline::Text(run) => {
                if body_paragraph && run.style.body_bold && !run.style.bold_emphasis {
                    run.style.bold = false;
                }
                if uniform_italic {
                    run.style.italic = false;
                    run.style.emphasis = false;
                    run.style.alternate_voice = false;
                    run.style.citation = false;
                }
                run.style.color = Rgba::BLACK;
                // Unified typesetting owns automatic word breaking too. A
                // book-wide CSS `hyphens: none` must not disable the reader's
                // dictionary; technical runs are still excluded during shaping.
                run.style.hyphenation = rebook_publication::HyphenationMode::Auto;
                // Unified typesetting starts from a neutral decoration layer.
                // Semantic/application decorations can opt back in explicitly.
                run.style.underline = false;
                if run.style.drop_cap.take().is_some() {
                    run.style.inline_size_scale = None;
                    run.style.keyword_size_scale = None;
                }
                let text_scale = scale
                    * run
                        .style
                        .inline_size_scale
                        .filter(|_| !block.kind.is_heading())
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .unwrap_or(1.0);
                run.style.size_scale = match run.style.baseline {
                    TextBaseline::Normal => text_scale,
                    TextBaseline::Superscript => text_scale * 0.70,
                    TextBaseline::Subscript => text_scale * 0.75,
                };
                if block.kind.is_heading()
                    || matches!(block.kind, TextBlockKind::DefinitionTerm { .. })
                {
                    run.style.bold = true;
                }
                if block.kind.is_heading() {
                    // Unified/focus typesetting owns heading presentation.
                    // Preserve inline emphasis in prose, but do not carry an
                    // authored block-level italic heading into focus mode.
                    run.style.italic = false;
                }
                if matches!(
                    block.kind,
                    TextBlockKind::Blockquote | TextBlockKind::QuoteAttribution
                ) {
                    run.style.bold = false;
                    run.style.italic = false;
                }
                if block.kind == TextBlockKind::Caption {
                    // Unnumbered structured captions keep authored subheadings.
                    // Other captions restore only their numbered label below.
                    caption_labels::neutral_emphasis(&mut run.style, preserve_caption_bold);
                }
            }
            Inline::Ruby(run) => {
                if body_paragraph {
                    for base in &mut run.base {
                        if base.style.body_bold && !base.style.bold_emphasis { base.style.bold = false; }
                    }
                }
                let authored_base = run
                    .base
                    .first()
                    .map_or(1.0, |r| r.style.size_scale)
                    .max(0.1);
                let base_scale = scale
                    * run
                        .base
                        .first()
                        .and_then(|r| r.style.inline_size_scale)
                        .filter(|_| !block.kind.is_heading())
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .unwrap_or(1.0);
                for base in &mut run.base {
                    base.style.size_scale = scale
                        * base.style.inline_size_scale
                            .filter(|_| !block.kind.is_heading())
                            .filter(|value| value.is_finite() && *value > 0.0)
                            .unwrap_or(1.0);
                    base.style.color = Rgba::BLACK;
                    base.style.underline = false;
                    if block.kind == TextBlockKind::Caption {
                        caption_labels::neutral_emphasis(&mut base.style, preserve_caption_bold);
                    }
                    if block.kind.is_heading() {
                        base.style.bold = true;
                    }
                }
                for annotation in &mut run.annotation {
                    annotation.style.size_scale =
                        base_scale * annotation.style.size_scale / authored_base;
                    annotation.style.color = Rgba::BLACK;
                    if block.kind == TextBlockKind::Caption {
                        caption_labels::neutral_emphasis(
                            &mut annotation.style,
                            preserve_caption_bold,
                        );
                    }
                }
            }
            Inline::Math(run) => run.size_scale = scale,
            Inline::Image(run) => run.size_scale = scale,
            Inline::Break => {}
        }
    }
    if generated_display {
        resolved.style.align = TextAlignment::Center;
        resolved.style.indent = 0.0;
        resolved.style.line_height = 1.0;
        resolved.style.margin_before = base_size * profile.media_gap_em;
        resolved.style.margin_after = base_size * profile.media_gap_em;
    }
    if block.kind == TextBlockKind::Caption {
        caption_labels::normalize(&mut resolved.content);
    }
    resolve_semantic_inline_presentation(&mut resolved.content, reader_style.writing_system);
    let link_blue = if reader_style.foreground.red > 128 {
        Rgba { red: 140, green: 180, blue: 245, alpha: 255 }
    } else {
        Rgba { red: 45, green: 104, blue: 210, alpha: 255 }
    };
    if block.kind != TextBlockKind::Caption {
        rebook_publication::media_references::style_links(&mut resolved.content, link_blue);
    }
    if matches!(
        block.kind,
        TextBlockKind::Paragraph
            | TextBlockKind::ListItem { .. }
            | TextBlockKind::DefinitionTerm { .. }
            | TextBlockKind::DefinitionDescription { .. }
            | TextBlockKind::FootnoteDefinition
    ) {
        for inline in &mut resolved.content {
            if let Inline::Text(run) = inline
                && run.style.color == reader_style.foreground
                && run.style.link_role == LinkRole::Normal
                && run.style.baseline == TextBaseline::Normal
                && run.link.as_ref().is_some_and(|url| {
                    url.website_url().is_none() && url.fragment().is_some()
                })
            {
                run.style.color = link_blue;
            }
        }
    }
    web_links::detect(&mut resolved.content);
    if block.style.code_role == Some(rebook_publication::CodeRole::Confirmed) {
        for inline in &mut resolved.content {
            if let Inline::Text(run) = inline {
                if let Some(colors) = run.style.syntax_colors {
                    run.style.color = if reader_style.foreground.red > 128 { colors.dark } else { colors.light };
                }
            }
        }
        // Preserve code indentation and deliberate blank lines.
        resolved.style.margin_start = block.style.margin_start.max(0.0);
        resolved.style.indent = block.style.indent.max(0.0);
        resolved.style.margin_before = block.style.margin_before;
        resolved.style.margin_after = block.style.margin_after
            + if block.style.hard_break_after { base_size * line_height } else { 0.0 };
    }
    if matches!(
        block.kind,
        TextBlockKind::Blockquote | TextBlockKind::QuoteAttribution
    ) {
        // Quote presentation stays neutral even when semantic emphasis restores
        // italics for Latin text or bold for CJK text (including translations).
        for inline in &mut resolved.content {
            if let Inline::Text(run) = inline {
                run.style.bold = false;
                run.style.italic = false;
            }
        }
    }
    if block.style.direction == rebook_publication::TextDirection::Ltr
        && !block.style.logical_alignment
        && block.style.authored_alignment == Some(TextAlignment::Start)
        && block
            .content
            .iter()
            .flat_map(Inline::text_runs)
            .any(|run| run.style.display_writing_system.is_some())
    {
        resolved.style.align = TextAlignment::Start;
    }
    Cow::Owned(resolved)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SemanticScriptClass {
    Cjk,
    ItalicFriendly,
    Neutral,
}

/// Apply the unified reader's emphasis to a translated note before it is
/// serialized for a popup. Keep the popup's own spacing and raw-note styles.
pub fn apply_translated_note_emphasis(content: &mut Vec<Inline>) {
    if let Some(language) = content.iter().flat_map(Inline::text_runs)
        .find_map(|run| run.style.display_writing_system)
    {
        resolve_semantic_inline_presentation(content, language);
    }
}

fn resolve_semantic_inline_presentation(
    content: &mut Vec<Inline>,
    fallback_writing_system: WritingSystem,
) {
    let original = std::mem::take(content);
    let mut titles = Vec::new();
    let mut opening = None;
    let mut offset = 0;
    for inline in &original {
        if let Inline::Text(run) = inline {
            for (at, ch) in run.text.char_indices() {
                if ch == '《' {
                    opening = Some(offset + at);
                }
                if ch == '》'
                    && let Some(start) = opening.take()
                {
                    titles.push(start..offset + at + ch.len_utf8());
                }
            }
            offset += run.text.len();
        } else {
            offset += '\u{fffc}'.len_utf8();
        }
    }
    let mut offset = 0;
    for inline in original {
        let base = offset;
        offset += match &inline {
            Inline::Text(r) => r.text.len(),
            _ => '\u{fffc}'.len_utf8(),
        };
        let Inline::Text(run) = inline else {
            content.push(inline);
            continue;
        };
        if !run.style.emphasis
            && !run.style.alternate_voice
            && !run.style.citation
            && !run.style.italic
        {
            content.push(Inline::Text(run));
            continue;
        }
        let spans = semantic_script_spans(&run.text, fallback_writing_system);
        if spans.is_empty() {
            content.push(Inline::Text(run));
            continue;
        }
        for (range, script) in spans {
            let mut cuts = vec![range.start, range.end];
            for title in &titles {
                for at in [title.start, title.end] {
                    if at > base + range.start && at < base + range.end {
                        cuts.push(at - base);
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for cut in cuts.windows(2) {
                let range = cut[0]..cut[1];
                let book_title = titles.iter().any(|t| t.contains(&(base + range.start)));
                let mut style = run.style;
            // CSS-only italics carry visual emphasis too. Adapt CJK spans to
            // bold, while semantic citations retain their existing neutral rule.
            let emphasized =
                style.emphasis || style.alternate_voice || (style.italic && !style.citation);
            match script {
                SemanticScriptClass::Cjk => {
                    if emphasized && !book_title {
                        style.bold = true;
                    }
                    style.italic = false;
                }
                SemanticScriptClass::ItalicFriendly | SemanticScriptClass::Neutral => {
                    if emphasized || style.citation {
                        style.italic = true;
                    }
                }
            }
            content.push(Inline::Text(TextRun {
                text: run.text[range].to_owned(),
                style,
                link: run.link.clone(),
            }));
            }
        }
    }
}

fn semantic_script_spans(
    text: &str,
    fallback_writing_system: WritingSystem,
) -> Vec<(Range<usize>, SemanticScriptClass)> {
    let mut clusters = text
        .grapheme_indices(true)
        .map(|(start, grapheme)| {
            (
                start..start + grapheme.len(),
                semantic_grapheme_script(grapheme),
                grapheme.chars().next(),
            )
        })
        .collect::<Vec<_>>();
    if clusters.is_empty() {
        return Vec::new();
    }
    let fallback = if fallback_writing_system == WritingSystem::Cjk {
        SemanticScriptClass::Cjk
    } else {
        SemanticScriptClass::ItalicFriendly
    };
    let mut next_strong = vec![None; clusters.len()];
    let mut next = None;
    for index in (0..clusters.len()).rev() {
        next_strong[index] = next;
        if clusters[index].1 != SemanticScriptClass::Neutral {
            next = Some(clusters[index].1);
        }
    }
    let mut previous = None;
    for (index, (_, script, first)) in clusters.iter_mut().enumerate() {
        if *script == SemanticScriptClass::Neutral {
            let right = next_strong[index];
            *script = if first.is_some_and(is_semantic_opening_punctuation) {
                right.or(previous).unwrap_or(fallback)
            } else if first.is_some_and(is_semantic_closing_punctuation) {
                previous.or(right).unwrap_or(fallback)
            } else {
                previous.or(right).unwrap_or(fallback)
            };
        }
        previous = Some(*script);
    }

    let mut spans: Vec<(Range<usize>, SemanticScriptClass)> = Vec::new();
    for (range, script, _) in clusters {
        if let Some((previous_range, previous_script)) = spans.last_mut()
            && *previous_script == script
            && previous_range.end == range.start
        {
            previous_range.end = range.end;
        } else {
            spans.push((range, script));
        }
    }
    spans
}

fn semantic_grapheme_script(grapheme: &str) -> SemanticScriptClass {
    for character in grapheme.chars() {
        match character.script() {
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul => {
                return SemanticScriptClass::Cjk;
            }
            Script::Latin | Script::Greek | Script::Cyrillic => {
                return SemanticScriptClass::ItalicFriendly;
            }
            _ => {}
        }
    }
    SemanticScriptClass::Neutral
}

fn is_semantic_opening_punctuation(character: char) -> bool {
    matches!(
        character,
        '《' | '〈' | '（' | '(' | '【' | '[' | '「' | '『' | '“' | '‘'
    )
}

fn is_semantic_closing_punctuation(character: char) -> bool {
    matches!(
        character,
        '》' | '〉' | '）' | ')' | '】' | ']' | '」' | '』' | '”' | '’'
    )
}

fn text_block_supports_space_justification(block: &TextBlock) -> bool {
    block.content.iter().all(|inline| match inline {
        Inline::Text(run) => run
            .text
            .chars()
            .all(|character| character != '\u{00a0}' && !linebreak::parley::is_cjk(character)),
        Inline::Ruby(_) => false,
        Inline::Math(_) | Inline::Image(_) | Inline::Break => true,
    })
}

fn text_display_writing_system(block: &TextBlock, fallback: WritingSystem) -> WritingSystem {
    block.content.iter().find_map(|inline| match inline {
        Inline::Text(run) => run.style.display_writing_system,
        _ => None,
    }).unwrap_or(fallback)
}

fn paragraph_indent_em(profile: &ReaderTypesetting, writing_system: WritingSystem) -> f32 {
    if profile.paragraph_indent_mode == ParagraphIndentMode::Custom {
        return profile.paragraph_indent_em;
    }

    match writing_system {
        WritingSystem::Cjk => 2.0,
        WritingSystem::Latin => 1.5,
        WritingSystem::Other | WritingSystem::Unknown => profile.paragraph_indent_em,
    }
}

fn unified_heading_scale(h1_scale: f32, level: u8) -> f32 {
    let emphasis = (h1_scale - 1.0).max(0.0);
    1.0 + emphasis
        * match level {
            1 => 1.0,
            2 => 0.72,
            3 => 0.45,
            4 => 0.25,
            5 => 0.12,
            _ => 0.05,
        }
}

fn dominant_paragraph_start_offset(fragments: &[&[Block]], content_width: f32) -> f32 {
    let mut offsets = fragments
        .iter()
        .flat_map(|blocks| blocks.iter())
        .filter_map(|block| match block {
            Block::Text(block) if block.kind == TextBlockKind::Paragraph => Some(
                (block.style.margin_start + content_width * block.style.margin_start_fraction)
                    .clamp(0.0, (content_width - 40.0).max(0.0)),
            ),
            Block::Text(_)
            | Block::Quote(_)
            | Block::Table(_)
            | Block::Image(_)
            | Block::Figure(_)
            | Block::Note(_)
            | Block::Separator(_)
            | Block::LineBreak
            | Block::PageBreak => None,
        })
        .collect::<Vec<_>>();
    if offsets.is_empty() {
        return 0.0;
    }
    offsets.sort_by(f32::total_cmp);
    offsets[(offsets.len() - 1) / 2]
}

fn apply_list_hanging_indent(
    layout: &mut Layout<TextBrush>,
    kind: TextBlockKind,
    marker_width: f32,
) {
    let TextBlockKind::ListItem { .. } = kind else {
        return;
    };
    // Keep wrapped list-item lines aligned with the text after the marker. The
    // marker remains in the leading area while continuation lines are indented.
    layout.set_text_indent(
        marker_width,
        IndentOptions {
            hanging: true,
            ..IndentOptions::default()
        },
    );
}

/// Bilingual cells/notes retain one text block. Its translated paragraphs get
/// independent LTR shaping/alignment while original paragraphs retain RTL.
fn rtl_translation_ranges(
    direction: rebook_publication::TextDirection,
    spans: &[StyledRange],
) -> Vec<std::ops::Range<usize>> {
    if direction != rebook_publication::TextDirection::Rtl {
        return Vec::new();
    }
    let Some(start) = spans
        .iter()
        .find(|span| span.style.display_writing_system.is_some())
        .map(|span| span.range.start)
    else {
        return Vec::new();
    };
    let end = spans
        .iter()
        .map(|span| span.range.end)
        .max()
        .unwrap_or(start);
    vec![start..end]
}

fn text_alignment(alignment: TextAlignment) -> Alignment {
    match alignment {
        TextAlignment::Start => Alignment::Start,
        TextAlignment::Center => Alignment::Center,
        TextAlignment::End => Alignment::End,
        TextAlignment::Justify => Alignment::Justify,
    }
}

fn fragments_are_standalone_cover(fragments: &[&[Block]], cover: Option<&PublicationUrl>) -> bool {
    let Some(cover) = cover else {
        return false;
    };
    let mut visible_blocks = fragments
        .iter()
        .flat_map(|blocks| blocks.iter())
        .filter(|block| !matches!(block, Block::LineBreak | Block::PageBreak));
    matches!(visible_blocks.next(), Some(Block::Image(image)) if &image.href == cover)
        && visible_blocks.next().is_none()
}

fn resolve_page_geometry(
    page_width: f32,
    page_height: f32,
    reader_style: &ReaderStyle,
) -> PageGeometry {
    let (content_left, content_width, column_count, continuation_offset_x) =
        resolve_horizontal_page_geometry(page_width, reader_style);
    let max_vertical_margin = page_height.mul_add(0.2, -8.0).max(20.0);
    let top_margin = reader_style.top_margin.min(max_vertical_margin);
    let bottom_margin = reader_style.bottom_margin.min(max_vertical_margin);
    let content_bottom = (page_height - bottom_margin).max(top_margin + 40.0);

    PageGeometry {
        left: content_left,
        top: top_margin,
        width: content_width,
        bottom: content_bottom,
        visible_pages: column_count,
        continuation_offset_x,
    }
}

fn resolve_horizontal_page_geometry(
    page_width: f32,
    reader_style: &ReaderStyle,
) -> (f32, f32, usize, f32) {
    let mut horizontal_margin = reader_style
        .horizontal_margin
        .min(page_width.mul_add(0.2, -8.0).max(20.0));
    if reader_style.minimum_content_width > 0.0 {
        let minimum_margin = reader_style.minimum_horizontal_margin.max(0.0);
        let margin_limit =
            ((page_width - reader_style.minimum_content_width) * 0.5).max(minimum_margin);
        horizontal_margin = horizontal_margin.max(minimum_margin).min(margin_limit);
    }
    let configured_column_gap = reader_style.column_gap.max(0.0);
    let double_available = page_width - horizontal_margin * 2.0 - configured_column_gap;
    let column_count = if reader_style.spread == SpreadMode::Double
        && double_available >= MIN_COLUMN_WIDTH * 2.0
    {
        2
    } else {
        1
    };
    let column_gap = if column_count == 2 {
        configured_column_gap
    } else {
        0.0
    };
    let column_divisor = if column_count == 2 { 2.0 } else { 1.0 };
    let content_width = ((page_width - horizontal_margin * 2.0 - column_gap) / column_divisor)
        .clamp(80.0, MAX_COLUMN_WIDTH);
    let spread_width = content_width * column_divisor + column_gap;
    let content_left = ((page_width - spread_width) / 2.0).max(horizontal_margin);
    (
        content_left,
        content_width,
        column_count,
        content_width + column_gap,
    )
}

/// Returns the horizontal start of the reading content for a viewport.
///
/// Reader chrome uses this to align its title with the exact same centered
/// single- or double-column geometry used by pagination.
pub fn reading_content_left(page_width: f32, reader_style: &ReaderStyle) -> f32 {
    resolve_horizontal_page_geometry(page_width, reader_style).0
}

/// Returns the width of one reading column for a viewport.
pub fn reading_content_width(page_width: f32, reader_style: &ReaderStyle) -> f32 {
    resolve_horizontal_page_geometry(page_width, reader_style).1
}

#[derive(Clone)]
struct StyledRange {
    ruby: Option<Arc<RubyPlacement>>,
    range: Range<usize>,
    style: TextStyle,
    footnote_reference_group: u32,
    hyphenation_suppressed: bool,
}

struct PreparedText {
    source_spans: Arc<[TextSourceSpan]>,
    ruby: Arc<[RubyPlacement]>,
    citations: Arc<[InlineCitationPlacement]>,
    layout: Arc<Layout<TextBrush>>,
    // Display a slice of the complete layout without changing source offsets.
    lines: Range<usize>,
    text: Arc<str>,
    source_text_start: usize,
    start_offset: f32,
    available_width: f32,
    inline_images: Arc<[InlineImage]>,
    hyphens: Arc<[PreparedHyphen]>,
}

/// A pronunciation layout anchored to its prose base's UTF-8 range.
#[derive(Clone)]
pub struct RubyPlacement {
    pub align_start: bool,
    pub range: Range<usize>,
    pub layout: Arc<Layout<TextBrush>>,
    pub offset_y: f32,
    pub spacing: f32,
    inset: f32,
    tail: f32,
    last: usize,
}

fn authored_tracking(style: &TextStyle, em: f32) -> f32 {
    match style.tracking {
        Some(ImageLength::Pixels(px)) => px,
        Some(ImageLength::Fraction(ratio)) => ratio * em,
        None => 0.0,
    }
    .clamp(-0.45 * em * style.size_scale, 4.0 * em)
}

struct RubySpec {
    range: Range<usize>,
    run: rebook_publication::RubyRun,
}

#[derive(Clone)]
struct PreparedHyphenGlyph {
    layout: Arc<Layout<TextBrush>>,
    text: Arc<str>,
    width: f32,
}

#[derive(Clone)]
struct PreparedHyphen {
    line_index: usize,
    glyph: PreparedHyphenGlyph,
}

struct PreparedTable {
    source: Option<SourceRange>,
    horizontal_offset: f32,
    column_widths: Vec<f32>,
    row_heights: Vec<f32>,
    cells: Vec<PreparedTableCell>,
    cell_padding: f32,
    center_content: bool,
    block_gap: f32,
    border: Rgba,
    header_fill: Rgba,
}

impl Default for PreparedTable {
    fn default() -> Self {
        Self {
            source: None,
            horizontal_offset: 0.0,
            column_widths: Vec::new(),
            row_heights: Vec::new(),
            cells: Vec::new(),
            cell_padding: 6.0,
            center_content: false,
            block_gap: TABLE_BLOCK_GAP,
            border: Rgba::BLACK,
            header_fill: Rgba {
                alpha: 0,
                ..Rgba::BLACK
            },
        }
    }
}

fn table_break_is_safe(table: &PreparedTable, row: usize) -> bool {
    row == table.row_heights.len()
        || !table
            .cells
            .iter()
            .any(|cell| cell.row < row && cell.row + cell.row_span > row)
}

fn next_safe_table_break(table: &PreparedTable, row_start: usize) -> usize {
    (row_start + 1..=table.row_heights.len())
        .find(|row| table_break_is_safe(table, *row))
        .unwrap_or(table.row_heights.len())
}

struct PreparedTableCell {
    row: usize,
    row_span: usize,
    column: usize,
    column_span: usize,
    header: bool,
    source: Option<SourceRange>,
    text: PreparedText,
    required_height: f32,
}

#[allow(
    clippy::cast_precision_loss,
    reason = "table column counts are bounded by the parsed table grid"
)]
fn fit_adaptive_column_widths(
    preferred_widths: &[f32],
    minimum_widths: &[f32],
    available_width: f32,
) -> Vec<f32> {
    if preferred_widths.is_empty() || available_width <= 0.0 {
        return Vec::new();
    }
    let minimum = minimum_widths
        .iter()
        .map(|width| width.max(1.0))
        .collect::<Vec<_>>();
    let minimum_total = minimum.iter().sum::<f32>();
    if minimum_total >= available_width {
        // Keep wider words in wider columns even when every minimum cannot
        // fit. Equal widths unnecessarily split long headers while wasting
        // room in shorter columns; emergency wrapping handles the remainder.
        return minimum
            .iter()
            .map(|width| available_width * width / minimum_total)
            .collect();
    }

    let preferred = preferred_widths
        .iter()
        .zip(&minimum)
        .map(|(width, minimum)| width.max(*minimum))
        .collect::<Vec<_>>();
    let preferred_total = preferred.iter().sum::<f32>();
    if preferred_total <= available_width {
        return preferred;
    }
    let mut fitted = {
        let available_flex = available_width - minimum_total;
        let preferred_flex = preferred
            .iter()
            .zip(&minimum)
            .map(|(width, minimum)| width - minimum)
            .sum::<f32>();
        preferred
            .iter()
            .zip(&minimum)
            .map(|(width, minimum)| {
                minimum + available_flex * ((*width - minimum) / preferred_flex.max(1.0))
            })
            .collect::<Vec<_>>()
    };
    let fitted_total = fitted.iter().sum::<f32>();
    if let Some(last) = fitted.last_mut() {
        *last += available_width - fitted_total;
    }
    fitted
}

#[derive(Clone)]
struct PreparedInlineImage {
    formula_presentation: Option<FormulaPresentation>,
    id: u64,
    index: usize,
    image: RasterImage,
    width: f32,
    height: f32,
    box_height: f32,
    offset_y: f32,
}

struct FixedPageReplacementRequest {
    text: String,
    rect: FixedPageTextRect,
    source: Option<SourceRange>,
}

fn fixed_page_replacement_block(text: &str, source: Option<SourceRange>) -> TextBlock {
    let mut content = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            content.push(Inline::Break);
        }
        if !line.is_empty() {
            content.push(Inline::Text(TextRun {
                text: line.to_owned(),
                style: TextStyle::default(),
                link: None,
            }));
        }
    }
    TextBlock {
        kind: TextBlockKind::Paragraph,
        content,
        style: rebook_publication::BlockStyle {
            line_height: 1.2,
            ..rebook_publication::BlockStyle::default()
        },
        source,
    }
}

fn content_visible_lines(prepared: &PreparedText) -> impl Iterator<Item = usize> + '_ {
    prepared
        .layout
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            // Empty publisher wrappers can produce a whitespace-only first line.
            // Keep source offsets intact and count rendered media as visible content.
            prepared.text.get(line.text_range()).is_some_and(|text| !text.trim().is_empty())
                || line
                    .items()
                    .any(|item| matches!(item, PositionedLayoutItem::InlineBox(item) if item.width > 0.0 || item.height > 0.0))
        })
        .map(|(index, _)| index)
}

fn consecutive_captions(blocks: &[&Block]) -> Vec<TextBlock> {
    blocks
        .iter()
        .map_while(|block| match block {
            Block::Text(caption) if caption.kind == TextBlockKind::Caption
                || caption.kind == TextBlockKind::QuoteAttribution && is_media_source(caption) =>
            {
                Some(caption.clone())
            }
            _ => None,
        })
        .collect()
}

pub fn is_media_source(caption: &TextBlock) -> bool {
    let text: String = caption.content.iter().flat_map(Inline::text_runs).map(|run| run.text.as_str()).collect();
    rebook_publication::media_notes::is_source(&text)
}

fn caption_authored_alignment(
    caption: &TextBlock,
    compound_caption: bool,
) -> Option<TextAlignment> {
    let hard_break = caption.content.iter().any(|inline| {
        matches!(inline, Inline::Break)
            || inline
                .text_runs()
                .iter()
                .any(|run| run.text.contains(['\n', '\r']))
    });
    if compound_caption || hard_break {
        caption.style.authored_alignment
    } else {
        None
    }
}

fn caption_has_natural_wrap(prepared: &PreparedText) -> bool {
    content_visible_lines(prepared).any(|index| {
        prepared.layout.get(index).is_some_and(|line| {
            matches!(
                line.break_reason(),
                parley::layout::BreakReason::Regular | parley::layout::BreakReason::Emergency
            )
        })
    })
}

fn edge_content_lines(prepared: &PreparedText) -> Range<usize> {
    let mut visible = content_visible_lines(prepared);
    let Some(start) = visible.next() else {
        return 0..0;
    };
    // Only omit edge whitespace; internal blank lines remain in the slice.
    start..visible.last().map_or(start + 1, |last| last + 1)
}

fn prepared_text_height(prepared: &PreparedText) -> f32 {
    if prepared.lines.is_empty() {
        return 0.0;
    }
    let Some(first) = prepared.layout.get(prepared.lines.start) else {
        return 0.0;
    };
    let Some(last) = prepared.layout.get(prepared.lines.end - 1) else {
        return 0.0;
    };
    (last.metrics().block_max_coord - first.metrics().block_min_coord).max(0.0)
}

fn prepared_flow_height(prepared: &PreparedText) -> f32 {
    if prepared.lines.is_empty() {
        return 0.0;
    }
    let Some(first) = prepared.layout.get(prepared.lines.start) else {
        return 0.0;
    };
    let Some(last) = prepared.layout.get(prepared.lines.end - 1) else {
        return 0.0;
    };
    let metrics = last.metrics();
    let line_box_bottom = metrics.block_min_coord + metrics.line_height;
    (metrics.block_max_coord.max(line_box_bottom) - first.metrics().block_min_coord).max(0.0)
}

fn resolve_text_measure(
    block: &TextBlock,
    content_width: f32,
    minimum_width: f32,
) -> (f32, f32, f32) {
    let first_line_indented = matches!(
        block.kind,
        TextBlockKind::Paragraph | TextBlockKind::Blockquote
    );
    let first_line_indent = if first_line_indented {
        block.style.indent
    } else {
        0.0
    };
    let block_indent = if first_line_indented {
        0.0
    } else {
        block.style.indent
    };
    let start_offset = (block_indent
        + block.style.margin_start
        + content_width * block.style.margin_start_fraction)
        .clamp(0.0, (content_width - minimum_width).max(0.0));
    let available_width = (content_width - start_offset).max(minimum_width);
    (start_offset, available_width, first_line_indent)
}

fn prepare_inline_content(
    block: &TextBlock,
    fallback_color: Rgba,
    typography: &ReaderTypography,
    available_width: f32,
    formula_fonts: formula_raster::Fonts<'_>,
    note_context: Option<TextContext>,
    unified_math: bool,
    website_icons: bool,
    inline_rasters: &[Option<RasterImage>],
    source_spans: &mut [TextSourceSpan],
    formula_context: Option<(&dyn BookSource, u64)>,
) -> (
    String,
    Vec<StyledRange>,
    Vec<PreparedInlineImage>,
    usize,
    Vec<InlineCitationPlacement>,
    Vec<RubySpec>,
    Vec<(usize, Range<usize>)>,
) {
    let mut image_text_ranges = Vec::new();
    let mut ruby_specs = Vec::new();
    let mut citations = Vec::new();
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut inline_images = Vec::new();
    let mut next_footnote_reference_group = 1_u32;
    let footnote_groups = if note_context.is_some() {
        paragraph_footnotes(block)
    } else {
        Vec::new()
    };
    let mut footnote_groups = footnote_groups.iter().enumerate().peekable();
    let prefix = if block.style.authored_list_marker.is_some() {
        String::new()
    } else {
        list_markers::prefix(block).unwrap_or_else(|| list_marker_prefix(block.kind))
    };
    if !prefix.is_empty() {
        let start = text.len();
        text.push_str(&prefix);
        spans.push(StyledRange {
            ruby: None,
            range: start..text.len(),
            style: TextStyle {
                color: fallback_color,
                ..TextStyle::default()
            },
            footnote_reference_group: 0,
            hyphenation_suppressed: true,
        });
    }
    let source_text_start = text.len();
    // The caller supplies inline-index boundaries; convert them while the
    // actual display text is built, including collapsed links and formulas.
    let boundaries = source_spans
        .iter()
        .map(|span| span.range.clone())
        .collect::<Vec<_>>();

    for (inline_index, inline) in block.content.iter().enumerate() {
        for (span, boundary) in source_spans.iter_mut().zip(&boundaries) {
            if boundary.start == inline_index {
                span.range.start = text.len();
            }
            if boundary.end == inline_index {
                span.range.end = text.len();
            }
        }
        match inline {
            Inline::Ruby(run) => {
                let start = text.len();
                for base in &run.base {
                    let at = text.len();
                    text.push_str(&base.text);
                    spans.push(StyledRange {
                        ruby: None,
                        range: at..text.len(),
                        style: base.style,
                        footnote_reference_group: 0,
                        hyphenation_suppressed: true,
                    });
                }
                if start != text.len() && !run.annotation.is_empty() {
                    ruby_specs.push(RubySpec {
                        range: start..text.len(),
                        run: (**run).clone(),
                    });
                }
            }
            Inline::Text(run) => {
                if unified_math && run.style.inline_role == InlineRole::PageMarker {
                    text.extend(std::iter::repeat_n('\u{2060}', run.text.chars().count()));
                    continue;
                }
                while footnote_groups.peek().is_some_and(|(_, range)| range.end <= inline_index) {
                    footnote_groups.next();
                }
                let footnote_group = footnote_groups.peek().copied()
                    .filter(|(_, range)| range.contains(&inline_index));
                if footnote_group.is_some_and(|(_, range)| range.start != inline_index) {
                    continue;
                }
                // A table symbol may also encode information in the cell itself.
                // Paint the authored glyph with the same hit target as a numbered note.
                let keep_symbol = note_context == Some(TextContext::Table)
                    && footnote_group.is_some()
                    && run.style.link_role == LinkRole::FootnoteReference
                    && rebook_publication::is_note_symbol(&run.text);
                let numbered_note = footnote_group.filter(|_| unified_math || keep_symbol);
                if run.style.inline_citation != 0
                    && inline_index > 0
                    && matches!(&block.content[inline_index-1], Inline::Text(previous) if previous.style.inline_citation == run.style.inline_citation)
                {
                    continue;
                }
                let website = website_icons
                    && !block.style.literal_links
                    && !matches!(block.kind, TextBlockKind::Preformatted | TextBlockKind::Blockquote | TextBlockKind::QuoteAttribution)
                    && run.style.inline_citation == 0
                    && run.style.inline_role == InlineRole::Normal
                    && run.style.link_role == LinkRole::Normal
                    && run
                        .link
                        .as_ref()
                        .and_then(PublicationUrl::website_url)
                        .is_some();
                if website
                    && inline_index > 0
                    && matches!(&block.content[inline_index-1],Inline::Text(previous) if previous.link==run.link && previous.style.inline_citation==0 && previous.style.inline_role==InlineRole::Normal && previous.style.link_role==LinkRole::Normal)
                {
                    continue;
                }
                let start = text.len();
                let mut style = run.style;
                if style.color == Rgba::BLACK {
                    style.color = fallback_color;
                }
                let footnote_reference = footnote_group.is_some();
                let website_group = 0x4000_0000 | next_footnote_reference_group;
                if website {
                    let original: String = block.content[inline_index..].iter().take_while(|inline| matches!(inline,Inline::Text(r) if r.link==run.link && r.style.inline_citation==0 && r.style.inline_role==InlineRole::Normal && r.style.link_role==LinkRole::Normal)).filter_map(|inline|match inline {Inline::Text(r)=>Some(r.text.as_str()),_=>None}).collect();
                    text.push_str(&footnote_icon_placeholder(&original));
                    citations.push(InlineCitationPlacement {
                        owner_id: block.style.reference_owner.or_else(|| {
                            block
                                .source
                                .as_ref()
                                .map(rebook_publication::source_block_identity)
                        }),
                        website: run
                            .link
                            .as_ref()
                            .and_then(PublicationUrl::website_url)
                            .map(str::to_owned),
                        owner: block.source.clone(),
                        range: start..text.len(),
                        original,
                        number: website_group,
                    });
                    next_footnote_reference_group = next_footnote_reference_group.saturating_add(1);
                    style.bold = false;
                    style.italic = false;
                    style.baseline = TextBaseline::Normal;
                } else if style.inline_citation != 0 {
                    let original: String = block.content[inline_index..].iter().take_while(|inline| matches!(inline, Inline::Text(r) if r.style.inline_citation == style.inline_citation)).filter_map(|i| match i { Inline::Text(r) => Some(r.text.as_str()), _ => None }).collect();
                    let number = if style.citation_number == 0 { style.inline_citation } else { style.citation_number };
                    let label = format!("[{number}]");
                    text.push_str(&label);
                    for _ in label.chars().count()..original.chars().count() {
                        text.push('\u{2060}');
                    }
                    citations.push(InlineCitationPlacement {
                        owner_id: block.style.reference_owner.or_else(|| {
                            block
                                .source
                                .as_ref()
                                .map(rebook_publication::source_block_identity)
                        }),
                        website: None,
                        owner: block.source.clone(),
                        range: start..text.len(),
                        original,
                        number: style.inline_citation,
                    });
                    style.size_scale *= 0.78;
                    style.baseline = TextBaseline::Superscript;
                    style.bold = false;
                    style.italic = false;
                } else if let Some((index, range)) = footnote_group {
                    let original: String = block.content[range.clone()].iter()
                        .flat_map(Inline::text_runs)
                        .map(|run| run.text.as_str())
                        .collect();
                    if unified_math || keep_symbol {
                        let number = if run.style.footnote_number == 0 {
                            index as u32 + 1
                        } else {
                            run.style.footnote_number
                        };
                        if keep_symbol {
                            text.push_str(&original);
                        } else {
                            let label = number.to_string();
                            text.push_str(&label);
                            text.extend(std::iter::repeat_n(
                                '\u{2060}',
                                original.chars().count().saturating_sub(label.len()),
                            ));
                            style.size_scale = 0.78;
                            style.baseline = TextBaseline::Superscript;
                            style.bold = false;
                            style.italic = false;
                        }
                        citations.push(InlineCitationPlacement {
                            owner_id: block.style.reference_owner.or_else(|| {
                                block
                                    .source
                                    .as_ref()
                                    .map(rebook_publication::source_block_identity)
                            }),
                            website: None,
                            owner: block.source.clone(),
                            range: start..text.len(),
                            original,
                            number: 0x2000_0000 | number,
                        });
                    } else {
                        text.push_str(&footnote_icon_placeholder(&original));
                    }
                } else {
                    text.push_str(&run.text);
                }
                let footnote_reference_group = if website {
                    website_group
                } else if style.inline_citation != 0 {
                    0x8000_0000 | style.inline_citation
                } else if footnote_reference {
                    let group =
                        numbered_note.map_or(next_footnote_reference_group, |(index, _)| {
                            0x2000_0000
                                | if run.style.footnote_number == 0 {
                                    index as u32 + 1
                                } else {
                                    run.style.footnote_number
                                }
                        });
                    next_footnote_reference_group = next_footnote_reference_group.saturating_add(1);
                    group
                } else {
                    0
                };
                spans.push(StyledRange {
                    ruby: None,
                    range: start..text.len(),
                    style,
                    footnote_reference_group,
                    hyphenation_suppressed: style.inline_citation != 0
                        || run.link.is_some()
                        || footnote_reference
                        || run.style.baseline != TextBaseline::Normal
                        || run.style.inline_role != InlineRole::Normal,
                });
            }
            Inline::Math(run) => {
                let id = u64::try_from(inline_images.len()).unwrap_or(u64::MAX);
                let display_padding = run.original.is_some() && run.display;
                let pad_x = if display_padding {
                    (typography.font_size * 0.4)
                        .max(6.0)
                        .min((available_width - 1.0).max(0.0) * 0.5)
                } else {
                    0.0
                };
                let pad_y = if display_padding {
                    (typography.font_size * 0.25).max(4.0)
                } else {
                    0.0
                };
                if let Ok((image, metrics)) = formula_raster::prepare(
                    run,
                    typography,
                    fallback_color,
                    (available_width - 2.0 * pad_x).max(1.0),
                    formula_fonts,
                    formula_context,
                )
                .and_then(|prepared| {
                    let metrics = prepared.vertical_metrics(prepared.height);
                    let image = prepared.into_tuple();
                    if !display_padding {
                        return Ok((image, metrics));
                    }
                    let height = image.2 + pad_y * 2.0;
                    formula_images::padded_display_row(
                        image,
                        None,
                        (available_width - pad_x * 2.0).max(1.0),
                        height,
                        pad_x,
                        pad_y,
                        false,
                    )
                    .map(|image| (image, metrics))
                    .ok_or_else(|| "Formula padding failed".to_owned())
                }) {
                    let (box_height, offset_y) = if display_padding {
                        // A display row already has symmetric internal padding;
                        // prose baseline adjustments would move it down again.
                        (image.2, 0.0)
                    } else {
                        metrics
                    };
                    inline_images.push(PreparedInlineImage {
                        // Native LaTeX formulas need the same preview hit target
                        // as formulas recognized from text or images.
                        formula_presentation: Some(FormulaPresentation {
                            original: image.0.clone(),
                            source: run.source.clone(),
                        }),
                        id,
                        index: text.len(),
                        width: image.1,
                        height: image.2,
                        box_height,
                        offset_y,
                        image: image.0,
                    });
                    if let Some(original) = run.original_text() {
                        let start = text.len();
                        text.extend(std::iter::repeat_n('\u{2060}', original.chars().count()));
                        citations.push(InlineCitationPlacement {
                            owner_id: block.style.reference_owner.or_else(|| {
                                block
                                    .source
                                    .as_ref()
                                    .map(rebook_publication::source_block_identity)
                            }),
                            website: None,
                            owner: block.source.clone(),
                            range: start..text.len(),
                            original,
                            number: 0,
                        });
                        spans.push(StyledRange {
                            ruby: None,
                            range: start..text.len(),
                            style: TextStyle {
                                color: fallback_color,
                                ..Default::default()
                            },
                            footnote_reference_group: 0,
                            hyphenation_suppressed: true,
                        });
                    }
                } else if let Some(original) = &run.original {
                    for run in original {
                        let start = text.len();
                        text.push_str(&run.text);
                        spans.push(StyledRange {
                            ruby: None,
                            range: start..text.len(),
                            style: run.style,
                            footnote_reference_group: 0,
                            hyphenation_suppressed: true,
                        });
                    }
                } else {
                    let start = text.len();
                    if let rebook_publication::MathSource::Latex { latex } = &run.source {
                        text.push('$');
                        text.push_str(latex);
                        text.push('$');
                    } else {
                        text.push_str(run.source.readable_text());
                    }
                    spans.push(StyledRange {
                        ruby: None,
                        range: start..text.len(),
                        style: TextStyle {
                            size_scale: run.size_scale,
                            color: fallback_color,
                            ..TextStyle::default()
                        },
                        footnote_reference_group: 0,
                        hyphenation_suppressed: true,
                    });
                }
            }
            Inline::Image(run) => {
                if unified_math && let Some(ocr) = &run.image.ocr_text {
                    let start = text.len();
                    text.push_str(ocr.display_text());
                    image_text_ranges.push((inline_index, start..text.len()));
                    spans.push(StyledRange { ruby: None, range: start..text.len(),
                        style: image_text::style(block, inline_index, run.size_scale, fallback_color,
                        ),
                        footnote_reference_group: 0, hyphenation_suppressed: ocr.literal,
                    });
                    continue;
                }
                let Some(image) = inline_rasters.get(inline_index).and_then(Clone::clone) else {
                    continue;
                };
                let id = u64::try_from(inline_images.len()).unwrap_or(u64::MAX);
                if unified_math
                    && let Some(formula) = &run.image.formula
                    && let Ok(mut rendered) = formula_images::inline(
                        formula,
                        run.size_scale,
                        typography,
                        fallback_color,
                        available_width,
                        formula_fonts,
                        image.clone(),
                        id,
                        text.len(),
                        formula_context,
                    )
                {
                    rendered.index = text.len();
                    inline_images.push(rendered);
                    continue;
                }
                let mut prepared =
                    prepare_inline_raster(run, image, typography, available_width, id, text.len());
                if !unified_math && let Some(formula) = &run.image.formula {
                    prepared.formula_presentation = Some(FormulaPresentation {
                        original: prepared.image.clone(),
                        source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
                    });
                }
                inline_images.push(prepared);
            }
            Inline::Break => {
                text.push('\n');
            }
        }
    }
    for (span, boundary) in source_spans.iter_mut().zip(&boundaries) {
        if boundary.end == block.content.len() {
            span.range.end = text.len();
        }
    }
    (
        text,
        spans,
        inline_images,
        source_text_start,
        citations,
        ruby_specs,
        image_text_ranges,
    )
}

#[allow(clippy::cast_precision_loss)]
fn prepare_inline_raster(
    run: &rebook_publication::InlineImageRun,
    image: RasterImage,
    typography: &ReaderTypography,
    available_width: f32,
    id: u64,
    index: usize,
) -> PreparedInlineImage {
    let intrinsic_width = image
        .origin
        .as_ref()
        .map_or(image.width, |o| o.width)
        .max(1) as f32;
    let intrinsic_height = image
        .origin
        .as_ref()
        .map_or(image.height, |o| o.height)
        .max(1) as f32;
    let aspect_ratio = intrinsic_width / intrinsic_height;
    let surrounding_scale = run.size_scale.max(0.1);
    let authored_height = run.image.style.height.map(|height| match height {
        ImageLength::Pixels(pixels) => typography.font_size * surrounding_scale * pixels / 16.0,
        ImageLength::Fraction(fraction) => typography.font_size * surrounding_scale * fraction,
    });
    let authored_width = run.image.style.width.map(|width| match width {
        ImageLength::Pixels(pixels) => typography.font_size * surrounding_scale * pixels / 16.0,
        ImageLength::Fraction(fraction) => available_width * fraction,
    });
    let (mut requested_width, mut requested_height) = if run.intrinsic_sizing {
        if let Some(height) = authored_height {
            (height * aspect_ratio, height)
        } else if let Some(width) = authored_width {
            (width, width / aspect_ratio)
        } else {
            let height = typography.font_size * surrounding_scale * intrinsic_height / 16.0;
            (height * aspect_ratio, height)
        }
    } else {
        let height = typography.font_size * run.size_scale;
        (height * aspect_ratio, height)
    };
    let minimum_height = typography.font_size * 0.2;
    let maximum_height = typography.font_size * 4.0;
    let height_scale =
        requested_height.clamp(minimum_height, maximum_height) / requested_height.max(1.0);
    requested_width *= height_scale;
    requested_height *= height_scale;
    let width_scale = (available_width / requested_width).min(1.0);
    let display_width = (requested_width * width_scale).max(1.0);
    let display_height = (requested_height * width_scale).max(1.0);
    let (box_height, offset_y) = inline_image_vertical_metrics(
        run.vertical_align,
        display_height,
        typography.font_size * surrounding_scale,
    );
    PreparedInlineImage {
        formula_presentation: None,
        id,
        index,
        image,
        width: display_width,
        height: display_height,
        box_height,
        offset_y,
    }
}

fn inline_image_vertical_metrics(
    alignment: InlineImageAlignment,
    image_height: f32,
    surrounding_em: f32,
) -> (f32, f32) {
    let baseline_shift = match alignment {
        InlineImageAlignment::Baseline => 0.0,
        // Formula rasters in legacy EPUBs commonly use `vertical-align: middle`
        // to request optical centering in the text band. Center the image between
        // the same 0.8-em ascent and 0.2-em descent used below instead of applying
        // CSS's x-height offset, which places tightly cropped formula glyphs too low.
        InlineImageAlignment::Middle => image_height * 0.5 - surrounding_em * 0.3,
        InlineImageAlignment::TextTop | InlineImageAlignment::Top => {
            image_height - surrounding_em * 0.8
        }
        InlineImageAlignment::TextBottom
        | InlineImageAlignment::Bottom
        | InlineImageAlignment::Sub => surrounding_em * 0.2,
        InlineImageAlignment::Super => -surrounding_em * 0.35,
    };
    // Parley positions inline boxes with their bottom on the baseline. Reserve
    // the complete ascent/descent envelope, then paint the raster inside that
    // box at the authored baseline shift. This prevents a middle/sub-aligned
    // formula from visually colliding with the following line.
    let ascent = surrounding_em * 0.8;
    let descent = surrounding_em * 0.2;
    let above_baseline = (image_height - baseline_shift).max(0.0).max(ascent);
    let below_baseline = baseline_shift.max(0.0).max(descent);
    let box_height = (above_baseline + below_baseline).max(image_height);
    let paint_offset = box_height - image_height + baseline_shift;
    (box_height, paint_offset)
}

fn positioned_line_content_end(line: crate::text_layout::Line<'_, TextBrush>) -> f32 {
    let mut glyph_end = 0.0_f32;
    let mut inline_end = 0.0_f32;
    for item in line.items() {
        match item {
            PositionedLayoutItem::GlyphRun(run) => {
                glyph_end = glyph_end.max(run.offset() + run.advance());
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

/// Reserves one compact glyph slot for a semantic footnote while retaining the
/// original scalar count used by source-offset mapping. Remaining scalars become
/// zero-width word joiners so markers such as `【3】` do not leave three ems of
/// blank space around the replacement icon.
fn footnote_icon_placeholder(marker: &str) -> String {
    marker
        .chars()
        .enumerate()
        .map(|(index, _)| if index == 0 { '0' } else { '\u{2060}' })
        .collect()
}

fn list_marker_prefix(kind: TextBlockKind) -> String {
    match kind {
        TextBlockKind::ListItem {
            marker_visible: false,
            ..
        } => String::new(),
        TextBlockKind::ListItem {
            ordered: true,
            ordinal,
            ..
        } => format!("{ordinal}.\u{00a0}"),
        TextBlockKind::ListItem { ordered: false, .. } => "•\u{00a0}".to_owned(),
        _ => String::new(),
    }
}

struct Paginator {
    page_text_start: Option<PageTextStart>,
    viewport: LayoutViewport,
    background: Rgba,
    left: f32,
    top: f32,
    width: f32,
    bottom: f32,
    column_has_content: bool,
    cursor_y: f32,
    pages: Vec<PageLayout>,
    items: Vec<PageItem>,
    // Kept out of ordinary paragraph gap measurement until page commit.
    floating_items: Vec<(usize, PageItem)>,
    center_standalone_image: bool,
    minimum_paragraph_gap: f32,
    previous_block_was_paragraph: bool,
    media_start_offset: f32,
    leading_gap: f32,
    pending_leading_gap: f32,
    forced_page_break: bool,
    active_quote: Option<ActiveQuote>,
    quote_padding: f32,
    authored: bool,
    filled_quotes: bool,
}

struct ActiveQuote {
    sources: Vec<SourceRange>,
    fill: Rgba,
    accent: Rgba,
    outer_gap: f32,
    decoration_index: Option<usize>,
    has_started: bool,
}

#[derive(Clone, Copy)]
struct PageGeometry {
    left: f32,
    top: f32,
    width: f32,
    bottom: f32,
    visible_pages: usize,
    continuation_offset_x: f32,
}

impl Paginator {
    fn new(
        viewport: LayoutViewport,
        background: Rgba,
        geometry: PageGeometry,
        center_standalone_image: bool,
        minimum_paragraph_gap: f32,
    ) -> Self {
        Self {
            viewport,
            background,
            left: geometry.left,
            page_text_start: None,
            top: geometry.top,
            width: geometry.width,
            bottom: geometry.bottom,
            column_has_content: false,
            cursor_y: geometry.top,
            pages: Vec::new(),
            items: Vec::new(),
            floating_items: Vec::new(),
            center_standalone_image,
            minimum_paragraph_gap: minimum_paragraph_gap.max(0.0),
            previous_block_was_paragraph: false,
            media_start_offset: 0.0,
            leading_gap: 0.0,
            pending_leading_gap: 0.0,
            forced_page_break: false,
            active_quote: None,
            quote_padding: QUOTE_VERTICAL_PADDING,
            authored: false,
            filled_quotes: false,
        }
    }

    fn begin_quote(&mut self, sources: Vec<SourceRange>, foreground: Rgba, outer_gap: f32) {
        self.previous_block_was_paragraph = false;
        self.ensure_minimum_spacing(outer_gap);
        self.active_quote = Some(ActiveQuote {
            sources,
            fill: if self.filled_quotes { quote_accent_for_foreground(foreground) } else { Rgba { alpha: 0, ..foreground } },
            accent: if self.filled_quotes { Rgba { alpha: 0, ..foreground } } else { quote_accent_for_foreground(foreground) },
            outer_gap,
            decoration_index: None,
            has_started: false,
        });
    }

    fn ensure_quote_decoration(&mut self) {
        let Some(active) = self.active_quote.as_ref() else {
            return;
        };
        if active.decoration_index.is_some() {
            return;
        }
        let continued_before = active.has_started;
        let sources = active.sources.clone();
        let fill = active.fill;
        let accent = active.accent;
        let index = self.items.len();
        self.items.push(PageItem::Quote(QuotePlacement {
            x: self.column_left(),
            y: self.cursor_y,
            width: self.width,
            height: self.quote_padding,
            continued_before,
            continued_after: false,
            fill,
            accent,
            sources,
        }));
        self.cursor_y = (self.cursor_y + self.quote_padding).min(self.bottom);
        if let Some(active) = self.active_quote.as_mut() {
            active.decoration_index = Some(index);
            active.has_started = true;
        }
    }

    fn pending_quote_padding(&self) -> f32 {
        self.active_quote.as_ref().map_or(0.0, |active| {
            if active.decoration_index.is_none() {
                self.quote_padding
            } else {
                0.0
            }
        })
    }

    fn update_quote_decoration(&mut self) {
        let Some(index) = self
            .active_quote
            .as_ref()
            .and_then(|active| active.decoration_index)
        else {
            return;
        };
        if let Some(PageItem::Quote(quote)) = self.items.get_mut(index) {
            quote.height = (self.cursor_y - quote.y).max(self.quote_padding);
        }
    }

    fn end_quote(&mut self) {
        if self.active_quote.is_none() {
            return;
        }
        let outer_gap = self
            .active_quote
            .as_ref()
            .map_or(self.quote_padding, |active| active.outer_gap);
        let decoration_index = self
            .active_quote
            .as_ref()
            .and_then(|active| active.decoration_index);
        if let Some(index) = decoration_index {
            self.cursor_y = (self.cursor_y + self.quote_padding).min(self.bottom);
            self.update_quote_decoration();
            if let Some(PageItem::Quote(quote)) = self.items.get_mut(index) {
                quote.continued_after = false;
            }
        } else if let Some(PageItem::Quote(quote)) = self.pages.last_mut().and_then(|page| {
            page.items
                .iter_mut()
                .rev()
                .find(|item| matches!(item, PageItem::Quote(_)))
        }) {
            quote.continued_after = false;
        }
        self.active_quote = None;
        self.previous_block_was_paragraph = false;
        self.add_preserved_spacing(outer_gap);
    }

    fn push_text(&mut self, prepared: &PreparedText, block: &TextBlock) -> Result<(), LayoutError> {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        self.forced_page_break = false;
        let is_paragraph = matches!(block.kind, TextBlockKind::Paragraph);
        let display_formula = matches!(block.content.as_slice(), [Inline::Math(run)] if run.original.is_some() && run.display);
        if display_formula {
            // Match standalone images: collapse the surrounding paragraph gap
            // into the media gap instead of adding both before the formula.
            self.ensure_minimum_spacing(block.style.margin_before);
        } else if is_paragraph && self.previous_block_was_paragraph {
            self.ensure_minimum_spacing(self.minimum_paragraph_gap);
        }
        if !display_formula {
            self.add_preserved_spacing(block.style.margin_before);
        }
        let [above, _, below, _] = if self.authored {
            decoration::insets(&block.style)
        } else {
            [0.; 4]
        };
        let clone_edges = block
            .style
            .decoration
            .as_ref()
            .is_some_and(|d| d.clone_edges);
        let initial_lines = if prepared.lines.start == 0 {
            prepared.layout.initial_line_count().min(prepared.lines.end)
        } else { 0 };
        if initial_lines > 0 && self.column_has_content
            && let Some(line) = prepared.layout.get(initial_lines - 1)
            && line.metrics().block_max_coord > self.bottom - self.cursor_y - self.pending_quote_padding()
        {
            self.advance_column();
        }
        let page_start_line = self.page_text_start.as_ref()
            .and_then(|start| start.line_in(prepared, block));
        if page_start_line.is_some() {
            self.page_text_start = None;
        }
        if page_start_line == Some(prepared.lines.start) && self.column_has_content {
            self.advance_column();
        }
        let mut line_start = prepared.lines.start;
        while line_start < prepared.lines.end {
            let first = prepared
                .layout
                .get(line_start)
                .ok_or(LayoutError::InvalidLayout)?;
            let first_top = first.metrics().block_min_coord;
            let extra_top = if clone_edges || line_start == prepared.lines.start {
                above.min((self.bottom - self.top) * 0.25)
            } else {
                0.
            };
            let mut line_end = line_start;
            let mut slice_height = 0.0;
            while line_end < prepared.lines.end {
                if line_end > line_start && page_start_line == Some(line_end) {
                    break;
                }
                let line = prepared
                    .layout
                    .get(line_end)
                    .ok_or(LayoutError::InvalidLayout)?;
                let candidate_height = line.metrics().block_max_coord - first_top;
                let extra_end = if clone_edges || line_end + 1 == prepared.lines.end {
                    below.min((self.bottom - self.top) * 0.25)
                } else {
                    0.
                };
                let remaining = self.bottom
                    - self.cursor_y
                    - self.pending_quote_padding()
                    - extra_top
                    - extra_end;
                if candidate_height > remaining && line_end > line_start {
                    break;
                }
                if candidate_height > remaining && self.column_has_content {
                    self.advance_column();
                    break;
                }
                slice_height = candidate_height.max(line.metrics().line_height);
                line_end += 1;
            }
            if line_end == line_start {
                continue;
            }
            // Do not start a quote decoration until its first text line fits on
            // this column. Otherwise a page boundary can retain an orphaned
            // accent bar above the actual quotation.
            self.ensure_quote_decoration();
            self.cursor_y += extra_top;
            let origin_x = self.column_left() + prepared.start_offset;
            let origin_y = self.cursor_y - first_top;
            self.items.push(PageItem::Text(TextPlacement {
                source_spans: Arc::clone(&prepared.source_spans),
                ruby: Arc::clone(&prepared.ruby),
                citations: Arc::clone(&prepared.citations),
                layout: Arc::clone(&prepared.layout),
                text: Arc::clone(&prepared.text),
                source_text_start: prepared.source_text_start,
                lines: line_start..line_end,
                origin_x,
                origin_y,
                available_width: prepared.available_width,
                source: block.source.clone(),
                inline_images: Arc::clone(&prepared.inline_images),
            }));
            for hyphen in prepared
                .hyphens
                .iter()
                .filter(|hyphen| (line_start..line_end).contains(&hyphen.line_index))
            {
                let line = prepared
                    .layout
                    .get(hyphen.line_index)
                    .ok_or(LayoutError::InvalidLayout)?;
                let glyph_line = hyphen
                    .glyph
                    .layout
                    .get(0)
                    .ok_or(LayoutError::InvalidLayout)?;
                self.items.push(PageItem::Text(TextPlacement {
                    source_spans: empty_text_source_spans(),
                    ruby: Arc::from([]),
                    citations: Arc::from([]),
                    layout: Arc::clone(&hyphen.glyph.layout),
                    text: Arc::clone(&hyphen.glyph.text),
                    source_text_start: 0,
                    lines: 0..1,
                    origin_x: origin_x + positioned_line_content_end(line),
                    origin_y: origin_y + line.metrics().baseline - glyph_line.metrics().baseline,
                    available_width: hyphen.glyph.width,
                    source: None,
                    inline_images: Arc::from([]),
                }));
            }
            self.pending_leading_gap = 0.0;
            self.column_has_content = true;
            self.cursor_y += slice_height;
            self.update_quote_decoration();
            line_start = line_end;
            if line_start < prepared.lines.end {
                self.advance_column();
            }
        }
        // Parley's glyph block bounds can be shorter than the complete line
        // box, especially after translation switches to a CJK fallback font.
        // Selection/highlight geometry covers the line box, so anchor the
        // authored paragraph margin after that same box before advancing.
        self.ensure_minimum_spacing(0.0);
        self.add_preserved_spacing(block.style.margin_after + below);
        self.update_quote_decoration();
        self.previous_block_was_paragraph = is_paragraph;
        Ok(())
    }

    fn push_table(&mut self, table: &PreparedTable, trailing_height: f32) {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        self.forced_page_break = false;
        self.previous_block_was_paragraph = false;
        if table.row_heights.is_empty() || table.column_widths.is_empty() {
            return;
        }
        self.ensure_minimum_spacing(table.block_gap);
        let mut row_start = 0;
        while row_start < table.row_heights.len() {
            let remaining = self.bottom - self.cursor_y;
            let mut height = 0.0;
            let mut last_safe_break = None;
            for row_end in row_start + 1..=table.row_heights.len() {
                let candidate = height + table.row_heights[row_end - 1];
                let required = candidate
                    + if row_end == table.row_heights.len() {
                        trailing_height
                    } else {
                        0.0
                    };
                if required > remaining && row_end > row_start + 1 {
                    break;
                }
                height = candidate;
                if table_break_is_safe(table, row_end) {
                    last_safe_break = Some((row_end, height));
                }
                if required > remaining {
                    break;
                }
            }
            let Some((row_end, chunk_height)) = last_safe_break else {
                if self.column_has_content {
                    self.advance_column();
                    continue;
                }
                let row_end = next_safe_table_break(table, row_start);
                let chunk_height = table.row_heights[row_start..row_end].iter().sum();
                self.push_table_chunk(table, row_start, row_end, chunk_height);
                row_start = row_end;
                if row_start < table.row_heights.len() {
                    self.advance_column();
                }
                continue;
            };
            let required = chunk_height
                + if row_end == table.row_heights.len() {
                    trailing_height
                } else {
                    0.0
                };
            if self.column_has_content
                && (chunk_height > remaining
                    || (required > remaining && required <= self.bottom - self.top))
            {
                self.advance_column();
                continue;
            }
            self.push_table_chunk(table, row_start, row_end, chunk_height);
            row_start = row_end;
            if row_start < table.row_heights.len() {
                self.advance_column();
            }
        }
        self.add_preserved_spacing(table.block_gap);
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "resolved grid coordinates come from bounded table spans and row content"
    )]
    fn push_table_chunk(
        &mut self,
        table: &PreparedTable,
        row_start: usize,
        row_end: usize,
        height: f32,
    ) {
        let table_y = self.cursor_y;
        let mut row_offsets = Vec::with_capacity(row_end - row_start + 1);
        row_offsets.push(0.0);
        for row_height in &table.row_heights[row_start..row_end] {
            row_offsets.push(row_offsets.last().copied().unwrap_or(0.0) + row_height);
        }
        let cells = table
            .cells
            .iter()
            .filter(|cell| cell.row >= row_start && cell.row + cell.row_span <= row_end)
            .map(|cell| {
                let local_row = cell.row - row_start;
                let cell_x = self.column_left()
                    + self.media_start_offset
                    + table.horizontal_offset
                    + table.column_widths[..cell.column].iter().sum::<f32>();
                let cell_y = table_y + row_offsets[local_row];
                let cell_width = table.column_widths[cell.column..cell.column + cell.column_span]
                    .iter()
                    .sum::<f32>();
                let cell_height = row_offsets[local_row + cell.row_span] - row_offsets[local_row];
                let text = cell
                    .text
                    .layout
                    .get(cell.text.lines.start)
                    .filter(|_| !cell.text.lines.is_empty())
                    .map(|first| {
                        let top_padding = if table.center_content {
                            ((cell_height - prepared_text_height(&cell.text)) / 2.0).max(0.0)
                        } else {
                            table.cell_padding
                        };
                        TextPlacement {
                            source_spans: empty_text_source_spans(),
                            ruby: Arc::clone(&cell.text.ruby),
                            citations: Arc::clone(&cell.text.citations),
                            layout: Arc::clone(&cell.text.layout),
                            text: Arc::clone(&cell.text.text),
                            source_text_start: cell.text.source_text_start,
                            lines: cell.text.lines.clone(),
                            origin_x: cell_x + table.cell_padding + cell.text.start_offset,
                            origin_y: cell_y + top_padding - first.metrics().block_min_coord,
                            available_width: cell.text.available_width,
                            source: cell.source.clone(),
                            inline_images: Arc::clone(&cell.text.inline_images),
                        }
                    });
                TableCellPlacement {
                    x: cell_x,
                    y: cell_y,
                    width: cell_width,
                    height: cell_height,
                    header: cell.header,
                    text,
                }
            })
            .collect();
        self.items.push(PageItem::Table(TablePlacement {
            source: table.source.clone(),
            cells,
            y: table_y,
            height,
            continued_before: row_start > 0,
            continued_after: row_end < table.row_heights.len(),
            border: table.border,
            header_fill: table.header_fill,
        }));
        self.pending_leading_gap = 0.0;
        self.column_has_content = true;
        self.cursor_y += height;
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "decoded image dimensions are bounded by publication resource limits"
    )]
    fn image_display_size(&self, image: &RasterImage, style: ImageStyle) -> (f32, f32) {
        let intrinsic_width = image
            .origin
            .as_ref()
            .map_or(image.width, |o| o.width)
            .max(1) as f32;
        let intrinsic_height = image
            .origin
            .as_ref()
            .map_or(image.height, |o| o.height)
            .max(1) as f32;
        let aspect_ratio = intrinsic_width / intrinsic_height;
        let content_height = self.bottom - self.top;
        let media_width = (self.width - self.media_start_offset).max(1.0);
        let containing_width = style.container_width.map_or(media_width, |w| w.resolve(media_width)).max(0.0);
        let containing_height = style.container_height.map(|h| h.resolve(content_height).max(0.0));
        let height = |h: ImageLength| match h {
            ImageLength::Pixels(v) => Some(v),
            ImageLength::Fraction(v) => containing_height.map(|h| h * v),
        };
        let explicit_height = style.height.and_then(height);
        let mut width = style.width.map(|w| w.resolve(containing_width))
            .or_else(|| explicit_height.map(|h| h * aspect_ratio)).unwrap_or(intrinsic_width).max(0.0);
        let mut height_used = explicit_height.unwrap_or(width / aspect_ratio).max(0.0);
        // Resolve CSS constraints first. Auto axes preserve the intrinsic ratio
        // unless simultaneous minimum/maximum constraints require distortion.
        let min_w = style.min_width.map_or(0.0, |w| w.resolve(containing_width));
        let min_h = style.min_height.and_then(height).unwrap_or(0.0);
        let max_w = style.max_width.map_or(f32::MAX, |w| w.resolve(containing_width)).max(min_w);
        let max_h = style.max_height.and_then(height).unwrap_or(f32::MAX).max(min_h);
        {
            if style.width.is_none() && explicit_height.is_none() {
                let scale = (max_w / width).min(max_h / height_used).min(1.0)
                    .max((min_w / width).max(min_h / height_used));
                width *= scale; height_used *= scale;
            } else if explicit_height.is_none() {
                let next = width.clamp(min_w, max_w);
                height_used = next / aspect_ratio; width = next;
            } else if style.width.is_none() {
                let next = height_used.clamp(min_h, max_h);
                width = next * aspect_ratio; height_used = next;
            }
        }
        width = width.clamp(min_w, max_w);
        height_used = height_used.clamp(min_h, max_h);
        if width <= 0.0 || height_used <= 0.0 { return (0.0, 0.0); }
        // Reader page fitting is separate from authored containing-block widths.
        // An auto image may overflow a narrow parent, as with overflow:visible.
        let scale = (media_width / width).min(content_height / height_used).min(1.0);
        (width * scale, height_used * scale)
    }

    fn image_visible_size(&self, image: &RasterImage, style: ImageStyle) -> (f32, f32) {
        let (w,h) = self.image_display_size(image, style);
        let width = style.clip_width.map_or(w, |v| {
            v.resolve((self.width-self.media_start_offset).max(1.0)).max(0.0).min(w)
        });
        let height = style.clip_height.map_or(h, |v| v.resolve(self.bottom-self.top).max(0.0).min(h));
        if width <= 0.0 || height <= 0.0 { (0.0,0.0) } else { (width,height) }
    }

    fn prepare_group(&mut self, content_height: f32, outer_gap: f32) {
        self.pending_leading_gap = outer_gap.max(0.0);
        self.ensure_minimum_spacing(outer_gap);
        let full_height = self.bottom - self.top;
        if content_height <= full_height
            && self.cursor_y + content_height > self.bottom
            && self.column_has_content
        {
            self.advance_column();
            self.leading_gap = self.leading_gap.max(outer_gap.max(0.0));
        }
    }

    fn keep_together_if_fits(&mut self, content_height: f32) {
        let content_height = content_height.max(0.0);
        let full_height = self.bottom - self.top;
        if content_height <= full_height
            && self.cursor_y + content_height > self.bottom
            && self.column_has_content
        {
            self.advance_column();
        }
    }

    fn push_image(
        &mut self,
        image: RasterImage,
        style: ImageStyle,
        source: Option<SourceRange>,
        text_layer: Option<FixedPageTextLayer>,
    ) -> Vec<FixedPageReplacementRequest> {
        self.push_image_with_gaps(
            image,
            style,
            source,
            text_layer,
            IMAGE_BLOCK_GAP,
            IMAGE_BLOCK_GAP,
        )
    }

    fn push_image_with_gaps(
        &mut self,
        image: RasterImage,
        style: ImageStyle,
        source: Option<SourceRange>,
        text_layer: Option<FixedPageTextLayer>,
        minimum_before: f32,
        minimum_after: f32,
    ) -> Vec<FixedPageReplacementRequest> {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        let restore_gap_on_empty_page = !self.column_has_content
            && self.items.is_empty()
            && !self.pages.is_empty()
            && !self.forced_page_break;
        self.forced_page_break = false;
        self.previous_block_was_paragraph = false;
        let (width, height) = self.image_display_size(&image, style);
        if width <= 0.0 || height <= 0.0 { return Vec::new(); }
        let (visible_width, visible_height) = self.image_visible_size(&image, style);
        if visible_width <= 0.0 || visible_height <= 0.0 { return Vec::new(); }

        let media_width = (self.width - self.media_start_offset).max(1.0);
        let block_gap = style.margin_before.max(minimum_before);
        let page_count_before_spacing = self.pages.len();
        self.ensure_minimum_spacing(block_gap);
        if self.cursor_y + visible_height > self.bottom && self.column_has_content {
            self.advance_column();
        }
        if restore_gap_on_empty_page || self.pages.len() > page_count_before_spacing {
            self.leading_gap = self.leading_gap.max(block_gap);
        }
        let x = self.column_left() + self.media_start_offset + (media_width - width) / 2.0;
        let replacements = text_layer.as_ref().map_or_else(Vec::new, |layer| {
            let Some(replacement) = layer.replacement.as_ref() else {
                return Vec::new();
            };
            if layer.width <= 0.0 || layer.height <= 0.0 {
                return Vec::new();
            }
            let scale_x = width / layer.width;
            let scale_y = height / layer.height;
            replacement
                .segments
                .iter()
                .map(|segment| FixedPageReplacementRequest {
                    text: segment.text.clone(),
                    rect: FixedPageTextRect {
                        x: x + segment.rect.x * scale_x,
                        y: self.cursor_y + segment.rect.y * scale_y,
                        width: segment.rect.width * scale_x,
                        height: segment.rect.height * scale_y,
                    },
                    source: fixed_page_replacement_source(source.as_ref(), segment),
                })
                .collect()
        });
        self.items.push(PageItem::Image(ImagePlacement {
            clip: (visible_width < width || visible_height < height).then_some(FixedPageTextRect { x, y: self.cursor_y, width: visible_width, height: visible_height,
            }),
            formula_presentation: None,
            image,
            x,
            y: self.cursor_y,
            width,
            height,
            source,
            text_layer,
            replacement: None,
        }));
        let trailing_gap = style.margin_after.max(minimum_after).max(0.0);
        self.pending_leading_gap = 0.0;
        if trailing_gap < self.bottom - self.top {
            self.pending_leading_gap = trailing_gap;
        }
        self.column_has_content = true;
        self.cursor_y += visible_height + trailing_gap;
        replacements
    }

    fn push_fixed_page_replacement(
        &mut self,
        prepared: &PreparedText,
        request: FixedPageReplacementRequest,
    ) -> Result<(), LayoutError> {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        let Some(first) = prepared.layout.get(0) else {
            return Ok(());
        };
        let Some(PageItem::Image(image)) = self.items.last_mut() else {
            return Err(LayoutError::InvalidLayout);
        };
        let padding = 1.5;
        let segment = FixedPageTextReplacementSegmentPlacement {
            full_text: (prepared.text.ends_with('…') && prepared.text.as_ref() != request.text)
                .then(|| Arc::from(request.text.as_str())),
            rect: request.rect,
            text: TextPlacement {
                source_spans: empty_text_source_spans(),
                ruby: Arc::clone(&prepared.ruby),
                citations: Arc::clone(&prepared.citations),
                layout: Arc::clone(&prepared.layout),
                text: Arc::clone(&prepared.text),
                source_text_start: prepared.source_text_start,
                lines: 0..prepared.layout.len(),
                origin_x: request.rect.x + padding,
                origin_y: request.rect.y + padding - first.metrics().block_min_coord,
                available_width: prepared.available_width,
                source: request.source,
                inline_images: Arc::clone(&prepared.inline_images),
            },
        };
        image
            .replacement
            .get_or_insert_with(|| FixedPageTextReplacementPlacement {
                segments: Vec::new(),
            })
            .segments
            .push(segment);
        Ok(())
    }

    fn ensure_minimum_spacing(&mut self, amount: f32) {
        let amount = amount.max(0.0);
        let Some(content_bottom) = self.current_content_bottom() else {
            if !self.pages.is_empty() && !self.forced_page_break {
                self.leading_gap = self.leading_gap.max(amount);
            }
            return;
        };
        self.pending_leading_gap = self.pending_leading_gap.max(amount);
        let target = content_bottom + amount;
        if target > self.bottom {
            self.advance_column();
            self.leading_gap = self.leading_gap.max(amount);
        } else {
            self.cursor_y = self.cursor_y.max(target);
        }
    }

    fn current_content_bottom(&self) -> Option<f32> {
        // Display-only hyphens are appended after their entire text placement.
        // The last one may belong to an earlier wrapped line, so it must not
        // replace the real paragraph bottom when collapsing semantic block gaps.
        self.items.iter().rev().find(|item| {
            !matches!(item, PageItem::Text(text) if text.source.is_none() && text.text.as_ref() == "\u{2010}")
        }).and_then(|item| match item {
            PageItem::Text(text) => text
                .lines
                .end
                .checked_sub(1)
                .and_then(|line| text.layout.get(line))
                .map(|line| {
                    let metrics = line.metrics();
                    let line_box_bottom = metrics.block_min_coord + metrics.line_height;
                    text.origin_y + metrics.block_max_coord.max(line_box_bottom)
                }),
            PageItem::Quote(quote) => Some(quote.y + quote.height),
            PageItem::FigureBody(body) => Some(body.y + body.height),
            PageItem::Image(image) => Some(image.visible_rect().y + image.visible_rect().height),
            PageItem::Table(table) => Some(table.y + table.height),
            PageItem::Fixed(canvas) => Some(canvas.bounds.y1 as f32),
            PageItem::Separator(separator) => Some(separator.y + separator.height),
        })
    }

    fn push_separator(&mut self) {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        self.forced_page_break = false;
        self.previous_block_was_paragraph = false;
        self.add_spacing(12.0);
        if self.cursor_y + 1.0 > self.bottom && self.column_has_content {
            self.advance_column();
        }
        self.items.push(PageItem::Separator(SeparatorPlacement {
            decoration: None,
            height: 1.,
            x: self.column_left() + self.width * 0.25,
            y: self.cursor_y,
            width: self.width * 0.5,
        }));
        self.pending_leading_gap = 0.0;
        self.column_has_content = true;
        self.cursor_y += 13.0;
    }

    fn add_spacing(&mut self, amount: f32) {
        let amount = amount.max(0.0);
        if self.cursor_y + amount > self.bottom && self.column_has_content {
            self.advance_column();
        } else {
            self.cursor_y += amount;
        }
    }

    fn add_preserved_spacing(&mut self, amount: f32) {
        let amount = amount.max(0.0);
        let page_height = self.bottom - self.top;
        let preserved_amount = if amount < page_height { amount } else { 0.0 };
        if self.cursor_y + amount > self.bottom && self.column_has_content {
            self.pending_leading_gap += preserved_amount;
            self.advance_column();
        } else {
            self.cursor_y += amount;
            if !self.column_has_content
                && self.items.is_empty()
                && !self.pages.is_empty()
                && !self.forced_page_break
            {
                self.leading_gap += preserved_amount;
            } else if self.column_has_content {
                self.pending_leading_gap += preserved_amount;
            }
        }
    }

    fn add_semantic_spacing(&mut self, amount: f32) {
        self.add_preserved_spacing(amount);
    }

    fn force_page(&mut self) {
        self.pending_leading_gap = 0.0;
        self.forced_page_break = true;
        if self.column_has_content || !self.items.is_empty() {
            self.advance_column();
        }
    }

    fn column_left(&self) -> f32 {
        self.left
    }

    fn advance_column(&mut self) {
        self.update_quote_decoration();
        if let Some(index) = self
            .active_quote
            .as_ref()
            .and_then(|active| active.decoration_index)
            && let Some(PageItem::Quote(quote)) = self.items.get_mut(index)
        {
            quote.continued_after = true;
            quote.height = (self.bottom - quote.y).max(quote.height);
        }
        let pending_leading_gap = self.pending_leading_gap;
        self.commit_page();
        if let Some(active) = self.active_quote.as_mut() {
            active.decoration_index = None;
        }
        self.leading_gap = self.leading_gap.max(pending_leading_gap);
    }

    fn commit_page(&mut self) {
        if !self.floating_items.is_empty() {
            let mut floats = self.floating_items.drain(..).peekable();
            let flow = std::mem::take(&mut self.items);
            for (index, item) in flow.into_iter().enumerate() {
                while floats.peek().is_some_and(|(at, _)| *at <= index) {
                    if let Some((_, float)) = floats.next() { self.items.push(float); }
                }
                self.items.push(item);
            }
            self.items.extend(floats.map(|(_, item)| item));
        }
        if self.items.is_empty() {
            self.cursor_y = self.top;
            return;
        }
        if self.center_standalone_image
            && let [PageItem::Image(image)] = self.items.as_mut_slice()
        {
            let available_height = self.bottom - self.top;
            let centered_y = self.top + ((available_height - image.height) / 2.0).max(0.0);
            let offset_y = centered_y - image.y;
            image.y = centered_y;
            if let Some(replacement) = image.replacement.as_mut() {
                for segment in &mut replacement.segments {
                    segment.rect.y += offset_y;
                    segment.text.origin_y += offset_y;
                }
            }
        }
        self.pages.push(PageLayout {
            decorations: Vec::new(),
            viewport: self.viewport,
            background: self.background,
            leading_gap: std::mem::take(&mut self.leading_gap),
            items: std::mem::take(&mut self.items),
        });
        self.column_has_content = false;
        self.cursor_y = self.top;
    }

    fn finish(mut self) -> Vec<PageLayout> {
        let _timing = timing::stage(timing::TimingStage::Pagination);
        self.commit_page();
        if self.pages.is_empty() {
            self.pages.push(PageLayout {
                decorations: Vec::new(),
                viewport: self.viewport,
                background: self.background,
                leading_gap: 0.0,
                items: Vec::new(),
            });
        }
        self.pages
    }
}

fn fixed_page_replacement_source(
    source: Option<&SourceRange>,
    segment: &rebook_publication::FixedPageTextReplacementSegment,
) -> Option<SourceRange> {
    let mut source = source?.clone();
    let start = source
        .start
        .text_offset
        .saturating_add(segment.source_offset);
    source.start.text_offset = start;
    source.end.spine = source.start.spine.clone();
    source.end.node.clone_from(&source.start.node);
    source.end.text_offset =
        start.saturating_add(u64::try_from(segment.text.chars().count()).unwrap_or(u64::MAX));
    Some(source)
}

/// Native layout errors.
#[derive(Debug, Error)]
pub enum LayoutError {
    #[error("viewport dimensions must be positive")]
    InvalidViewport,
    #[error("text layout produced inconsistent line metrics")]
    InvalidLayout,
    #[error(transparent)]
    Publication(#[from] PublicationError),
    #[error("image decode failed: {0}")]
    Image(#[from] ImageError),
}

#[cfg(test)]
mod tests {

    #[test]
    fn media_description_and_credit_use_shared_unified_typography_and_preserve_book_styles() {
        let source=EmptySource::new("media-type");
        let description=TextBlock {kind:TextBlockKind::QuoteAttribution,
            content:vec![Inline::Text(TextRun{text:"Description of this diagram.".into(),style:TextStyle{bold:true,size_scale:2.0,..Default::default()},link:None})],
            style:BlockStyle {indent:64.0,margin_start:80.0,authored_alignment:Some(TextAlignment::Start),..Default::default()},source:None};
        let mut credit=description.clone();credit.kind=TextBlockKind::QuoteAttribution;
        if let Inline::Text(run)=&mut credit.content[0] {run.text="© Diagram author".into();}
        let mut engine=LayoutEngine::new();
        for foreground in [Rgba::BLACK,Rgba {red:255,green:255,blue:255,alpha:255}] {
            let style=ReaderStyle {foreground,typesetting:ReaderTypesetting::unified(),..Default::default()};
            let captions=[description.clone(),credit.clone()];
            let shaped=engine.shape_figure_captions(&source,&captions,&style,300.0,true).unwrap();
            for (_,resolved) in &shaped {
                assert_eq!(resolved.style.indent,0.0);assert_eq!(resolved.style.margin_start,0.0);
                for run in resolved.content.iter().flat_map(Inline::text_runs) {
                    assert!((run.style.size_scale-style.typesetting.caption_font_scale).abs()<0.001);
                    assert!(!run.style.bold);
                }
            }
            let run=shaped[1].1.content.iter().flat_map(Inline::text_runs).next().unwrap();
            assert_eq!((run.style.color.red,run.style.color.green,run.style.color.blue),(foreground.red,foreground.green,foreground.blue));
            assert!(run.style.color.alpha<foreground.alpha);
        }
        assert_eq!(resolve_text_block(&description,&ReaderStyle::default(),TextContext::Flow).as_ref(),&description);
    }

    #[test]
    fn unified_bold_normalizes_only_profiled_body_and_preserves_local_emphasis() {
        let mut block = TextBlock { kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {text:"A deliberately bold paragraph.".into(),
                style:TextStyle {bold:true,..Default::default()},link:None})],
            style:Default::default(),source:None };
        let style = ReaderStyle {typesetting:ReaderTypesetting::unified(),..Default::default()};
        let bold = |b:&TextBlock| b.content.iter().flat_map(Inline::text_runs).all(|r|r.style.bold);
        assert!(bold(&resolve_text_block(&block,&style,TextContext::Flow)));
        if let Inline::Text(r)=&mut block.content[0] {r.style.body_bold=true;}
        assert!(!bold(&resolve_text_block(&block,&style,TextContext::Flow)));
        assert!(bold(&resolve_text_block(&block,&ReaderStyle::default(),TextContext::Flow)));
        if let Inline::Text(r)=&mut block.content[0] {r.style.bold_emphasis=true;}
        assert!(bold(&resolve_text_block(&block,&style,TextContext::Flow)));
    }
    #[test]
    fn unified_illustration_recovers_tiny_css_without_resizing_icons_formulas_or_classic() {
        let mut image = rebook_publication::ImageBlock {
            decoration: None,
            href: PublicationUrl::parse("figure.png").unwrap(),
            alt: String::new(),
            style: ImageStyle {
                width: Some(ImageLength::Pixels(68.64)),
                max_width: Some(ImageLength::Fraction(1.0)),
                ..Default::default()
            },
            source: None,
            text_layer: None,
            formula: None,
            formula_image: false,
            ocr_text: None,
        };
        let mut raster = RasterImage {
            width: 1358,
            height: 525,
            pixels: vec![].into(),
            origin: None,
            blob: None,
            deferred: None,
        };
        assert!(
            normalized_image_style(&image, &raster, true, None)
                .width
                .is_none()
        );
        assert_eq!(
            normalized_image_style(&image, &raster, false, None),
            image.style
        );
        let original = image.style;
        image.style.width = Some(ImageLength::Fraction(1.0));
        image.style.max_width = Some(ImageLength::Pixels(68.64));
        assert!(
            normalized_image_style(&image, &raster, true, None)
                .max_width
                .is_none()
        );
        image.style = original;
        image.formula_image = true;
        assert_eq!(
            normalized_image_style(&image, &raster, true, None),
            image.style
        );
        image.formula_image = false;
        raster.width = 96;
        assert_eq!(
            normalized_image_style(&image, &raster, true, None),
            image.style
        );
        raster.width = 1358;
        image.style.width = Some(ImageLength::Fraction(0.2));
        assert_eq!(
            normalized_image_style(&image, &raster, true, None),
            image.style
        );
    }
    #[test]
    fn filled_mobile_quotes_share_body_width_without_an_accent_and_continue_across_pages() {
        let source=EmptySource::new("filled-quotes");
        let paragraph=TextBlock {kind:TextBlockKind::Blockquote,
            content:vec![Inline::Text(TextRun{text:"A quoted passage with enough words to extend across several lines. ".repeat(35),style:Default::default(),link:None})],
            style:Default::default(),source:None};
        let section=Section{id:SpineItemId::new("q").unwrap(),href:PublicationUrl::parse("q.xhtml").unwrap(),
            blocks:vec![Block::Quote(rebook_publication::QuoteBlock{body:vec![paragraph],attribution:None,source:None})],anchors:vec![]};
        let mut style=ReaderStyle {typesetting:ReaderTypesetting::unified(),..Default::default()};
        style.typesetting.quote_style=QuoteStyle::Filled;
        let mut engine=LayoutEngine::new();let layout=engine.layout_section(&source,&section,LayoutViewport::new(360,300).unwrap(),&style).unwrap();
        let quotes:Vec<_>=layout.pages.iter().flat_map(|p|&p.items).filter_map(|i|if let PageItem::Quote(q)=i{Some(q)}else{None}).collect();
        assert!(quotes.len()>1);
        assert!(quotes.iter().all(|q|q.fill.alpha>0&&q.accent.alpha==0));
        assert!(quotes[0].continued_after&&quotes[1].continued_before);
        assert!((quotes[0].x-style.horizontal_margin).abs()<0.1);
        assert!((quotes[0].width-(360.-style.horizontal_margin*2.)).abs()<0.1);
    }
    mod reading_regressions {
        include!("reading_regressions.rs");
    }
    include!("shaping_reuse_tests.rs");

    #[test]
    fn code_and_quote_urls_keep_their_visible_text_and_click_targets() {
        let url = "https://example.com/source";
        let mut engine = LayoutEngine::new();
        for kind in [TextBlockKind::Preformatted, TextBlockKind::Blockquote, TextBlockKind::QuoteAttribution, TextBlockKind::Caption,
        ] {
            let block = TextBlock {
                kind, style: rebook_publication::BlockStyle { literal_links: true, ..Default::default() },
                content: vec![Inline::Text(TextRun { text: url.into(), link: Some(PublicationUrl::website(url).unwrap()), style: TextStyle::default(),
                })],
                source: None,
            };
            for unified in [false, true] {
                let style = ReaderStyle { website_icons: true,
                    typesetting: if unified { ReaderTypesetting::unified() } else { ReaderTypesetting::default() }, ..Default::default() };
                let resolved = resolve_text_block(&block, &style, TextContext::Flow);
                let shaped = engine.shape_text(&resolved, &style, 600.0);
                assert_eq!(shaped.text.as_ref(), url, "{kind:?} unified={unified}");
                assert!(shaped.citations.is_empty());
                assert!(matches!(&resolved.content[0],Inline::Text(run) if run.link.is_some()));
            }
        }
    }

    #[test]
    fn preformatted_only_uses_monospace_after_code_confirmation() {
        let mut block = TextBlock {
            kind: TextBlockKind::Preformatted,
            content: vec![],
            style: rebook_publication::BlockStyle { literal_links: true, ..Default::default() },
            source: None,
        };
        let fonts = ReaderTypography::default();
        for script in [WritingSystem::Latin, WritingSystem::Cjk] {
            block.style.code_role = Some(rebook_publication::CodeRole::Candidate);
            assert_eq!(fonts.block_stack(&block, script), fonts.default_stack_for(script));
            block.style.code_role = Some(rebook_publication::CodeRole::Confirmed);
            assert_eq!(fonts.block_stack(&block, script), fonts.monospace_stack_for(script));
        }
    }

    #[test]
    fn syntax_colors_follow_theme_while_code_spacing_and_sources_are_unchanged() {
        let colors = rebook_publication::SyntaxColors {
            light: Rgba { red: 180, green: 20, blue: 90, alpha: 255,
            },
            dark: Rgba { red: 230, green: 150, blue: 210, alpha: 255,
            },
        };
        let block = TextBlock {
            kind: TextBlockKind::Preformatted,
            content: vec![Inline::Text(TextRun { text: "  let x = 1;\n".into(), link: None, style: TextStyle { syntax_colors: Some(colors), ..Default::default() },
            })],
            style: rebook_publication::BlockStyle { code_role: Some(rebook_publication::CodeRole::Confirmed), literal_links: true, margin_start: 16.0, margin_after: 0.0, ..Default::default() }, source: None,
        };
        for (foreground, expected) in [(Rgba::BLACK, colors.light), (Rgba { red: 255, green: 255, blue: 255, alpha: 255,
                }, colors.dark,
            ),
        ] {
            let style = ReaderStyle { foreground, typesetting: ReaderTypesetting::unified(), ..Default::default() };
            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            assert_eq!(resolved.style.margin_start, 16.0);
            assert_eq!(resolved.style.margin_after, 0.0);
            assert!(matches!(&resolved.content[0], Inline::Text(run) if run.text == "  let x = 1;\n" && run.style.color == expected));
            let mut separated = block.clone();
            separated.style.hard_break_after = true;
            let separated = resolve_text_block(&separated, &style, TextContext::Flow);
            assert!(separated.style.margin_after >= style.typography.font_size);
        }
    }

    #[test]
    fn rtl_website_icons_keep_paragraph_direction_and_physical_alignment() {
        use rebook_publication::{BlockStyle, TextDirection};
        let mut block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "http://www.heliconbooks.com".into(),
                link: Some(PublicationUrl::website("http://www.heliconbooks.com").unwrap()),
                style: TextStyle::default(),
            })],
            style: BlockStyle {
                direction: TextDirection::Rtl,
                ..Default::default()
            },
            source: None,
        };
        let mut engine = LayoutEngine::new();
        let reader_style = ReaderStyle {
            website_icons: true,
            ..Default::default()
        };
        for (logical, align, right) in [
            (true, TextAlignment::Start, true),
            (false, TextAlignment::End, true),
            (false, TextAlignment::Start, false),
            (true, TextAlignment::End, false),
        ] {
            block.style.logical_alignment = logical;
            block.style.align = align;
            let prepared = engine.shape_text(&block, &reader_style, 400.0);
            assert!(prepared.layout.is_rtl());
            assert_eq!(prepared.citations.len(), 1);
            let x = prepared.layout.get(0).unwrap().metrics().offset;
            assert!(
                if right { x > 350.0 } else { x.abs() < 1.0 },
                "{logical} {align:?}: {x}"
            );
        }
        block.style.direction = TextDirection::Ltr;
        block.style.align = TextAlignment::Start;
        let prepared = engine.shape_text(&block, &reader_style, 400.0);
        assert!(!prepared.layout.is_rtl());
        assert!(prepared.layout.get(0).unwrap().metrics().offset.abs() < 1.0);
    }

    #[test]
    fn bilingual_rtl_block_keeps_original_right_and_translation_left() {
        use rebook_publication::{BlockStyle, TextDirection};
        let run = |text: &str, translated: bool| {
            Inline::Text(TextRun {
                text: text.into(),
                link: None,
                style: TextStyle {
                    display_writing_system: translated.then_some(WritingSystem::Latin),
                    ..Default::default()
                },
            })
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                run("?????", false),
                Inline::Break,
                run("Translation (example).", true),
            ],
            style: BlockStyle {
                direction: TextDirection::Rtl,
                ..Default::default()
            },
            source: None,
        };
        let prepared = LayoutEngine::new().shape_text(&block, &ReaderStyle::default(), 400.0);
        assert!(prepared.layout.get(0).unwrap().metrics().offset > 250.0);
        assert!(prepared.layout.get(1).unwrap().metrics().offset.abs() < 1.0);
        for item in prepared.layout.get(1).unwrap().items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                assert!(!run.run().is_rtl());
            }
        }
        let mut translated = block.clone();
        translated.content.remove(0);
        translated.content.remove(0);
        translated.style.direction = TextDirection::Ltr;
        translated.style.authored_alignment = Some(TextAlignment::Start);
        translated.style.logical_alignment = false;
        let reader_style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        assert_eq!(
            resolve_text_block(&translated, &reader_style, TextContext::Flow)
                .style
                .align,
            TextAlignment::Start
        );
    }
    use super::*;

    #[test]
    fn unified_semantic_styles_follow_each_mixed_script_span() {
        let emphasis = TextStyle {
            italic: true,
            emphasis: true,
            ..TextStyle::default()
        };
        let citation = TextStyle {
            italic: true,
            citation: true,
            ..TextStyle::default()
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                Inline::Text(TextRun {
                    text: "重点 important 结论".into(),
                    style: emphasis,
                    link: None,
                }),
                Inline::Text(TextRun {
                    text: "《Rolling Stone》杂志".into(),
                    style: citation,
                    link: None,
                }),
            ],
            style: BlockStyle::default(),
            source: None,
        };
        let reader_style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            writing_system: WritingSystem::Cjk,
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &reader_style, TextContext::Flow);
        let runs = resolved
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(
            runs.iter()
                .any(|run| { run.text.contains("重点") && run.style.bold && !run.style.italic })
        );
        assert!(
            runs.iter().any(|run| {
                run.text.contains("important") && !run.style.bold && run.style.italic
            })
        );
        assert!(
            runs.iter()
                .any(|run| { run.text.contains("结论") && run.style.bold && !run.style.italic })
        );
        assert!(runs.iter().any(|run| {
            run.text.contains("Rolling Stone") && run.style.citation && run.style.italic
        }));
        assert!(
            runs.iter().any(|run| {
                run.text.contains("杂志") && run.style.citation && !run.style.italic
            })
        );
    }

    #[test]
    fn unified_css_italics_become_bold_for_chinese_translation_only() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "\u{63a8}\u{8350}\u{5e8f} Scott Mitchell \u{524d}\u{8a00}".into(),
                style: TextStyle {
                    italic: true,
                    display_writing_system: Some(WritingSystem::Cjk),
                    ..Default::default()
                },
                link: Some(PublicationUrl::parse("preface.xhtml").unwrap()),
            })],
            style: Default::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            writing_system: WritingSystem::Latin,
            ..Default::default()
        };
        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        let runs: Vec<_> = resolved
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                _ => None,
            })
            .collect();
        assert!(
            runs.iter()
                .any(|run| run.text.contains("\u{63a8}\u{8350}\u{5e8f}")
                    && run.style.bold
                    && !run.style.italic)
        );
        assert!(
            runs.iter().any(|run| run.text.contains("Scott Mitchell")
                && !run.style.bold
                && run.style.italic)
        );
        assert!(runs.iter().any(|run| run.text.contains("\u{524d}\u{8a00}")
            && run.style.bold
            && !run.style.italic));
        assert!(
            runs.iter()
                .all(|run| run.link.as_ref().unwrap().path() == "preface.xhtml")
        );
        let book = resolve_text_block(&block, &ReaderStyle::default(), TextContext::Flow);
        assert!(
            matches!(&book.content[0],Inline::Text(run) if run.style.italic && !run.style.bold)
        );
    }

    #[test]
    fn book_typesetting_keeps_authored_semantic_tag_presentation() {
        let style = TextStyle {
            italic: true,
            emphasis: true,
            ..TextStyle::default()
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "中文强调".into(),
                style,
                link: None,
            })],
            style: BlockStyle::default(),
            source: None,
        };

        let resolved = resolve_text_block(&block, &ReaderStyle::default(), TextContext::Flow);

        assert!(matches!(resolved, Cow::Borrowed(_)));
        let Inline::Text(run) = &resolved.content[0] else {
            panic!("expected text run");
        };
        assert!(run.style.italic);
        assert!(!run.style.bold);
    }

    #[test]
    fn focus_layout_omits_semantic_footnote_definitions_from_the_main_flow() {
        let block = Block::Text(TextBlock {
            kind: TextBlockKind::FootnoteDefinition,
            content: vec![Inline::Text(TextRun {
                text: "Footnote body".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: Default::default(),
            source: None,
        });

        assert!(should_layout_flow_block(&block, &ReaderStyle::default()));
        assert!(!should_layout_flow_block(
            &block,
            &ReaderStyle {
                focus_footnote_icons: true,
                ..ReaderStyle::default()
            }
        ));
    }

    #[test]
    fn unified_layout_hides_note_sections_while_book_layout_keeps_them() {
        let body = Block::Text(TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "Endnote body".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: Default::default(),
            source: None,
        });
        let section_note = Block::Note(rebook_publication::NoteBlock {
            kind: NoteBlockKind::Section,
            blocks: vec![body.clone()],
            source: None,
        });
        let definition_note = Block::Note(rebook_publication::NoteBlock {
            kind: NoteBlockKind::Definition,
            blocks: vec![body],
            source: None,
        });

        let mut output = Vec::new();
        collect_layout_blocks(
            std::slice::from_ref(&section_note),
            &ReaderStyle::default(),
            &mut output,
        );
        assert_eq!(output.len(), 1);

        output.clear();
        collect_layout_blocks(
            std::slice::from_ref(&section_note),
            &ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            },
            &mut output,
        );
        assert!(output.is_empty());

        output.clear();
        collect_layout_blocks(
            std::slice::from_ref(&definition_note),
            &ReaderStyle {
                focus_footnote_icons: true,
                ..ReaderStyle::default()
            },
            &mut output,
        );
        assert!(output.is_empty());
    }

    #[test]
    fn numbered_note_optical_gap_changes_advance_without_changing_text() {
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(
            include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf").as_slice(),
        ))]);
        let typography = ReaderTypography::default();
        for text in ["x1", "x 1"] {
            let end = text.len() - 1;
            let mut spans = vec![
                StyledRange {
                    ruby: None,
                    range: 0..end,
                    style: TextStyle::default(),
                    footnote_reference_group: 0,
                    hyphenation_suppressed: false,
                },
                StyledRange {
                    ruby: None,
                    range: end..text.len(),
                    style: TextStyle {
                        inline_citation: 1,
                        size_scale: 0.78,
                        baseline: TextBaseline::Superscript,
                        ..Default::default()
                    },
                    footnote_reference_group: 0x8000_0001,
                    hyphenation_suppressed: true,
                },
            ];
            let mut normal = engine.build_text_layout(
                text,
                &spans,
                &[],
                "Literata",
                &typography,
                1.5,
                Rgba::BLACK,
                &[],
                rebook_publication::TextDirection::Auto,
            );
            normal.break_all_lines(None);
            spans[1].footnote_reference_group = 0x2000_0001;
            let mut padded = engine.build_text_layout(
                text,
                &spans,
                &[],
                "Literata",
                &typography,
                1.5,
                Rgba::BLACK,
                &[],
                rebook_publication::TextDirection::Auto,
            );
            padded.break_all_lines(None);
            let expected = if text.contains(' ') {
                0.0
            } else {
                typography.font_size * 0.12
            };
            assert!(
                (padded.width() - normal.width() - expected).abs() < 0.01,
                "{text}: padded={}, normal={}, expected={expected}",
                padded.width(),
                normal.width()
            );
            assert_eq!(padded.get(0).unwrap().text_range(), 0..text.len());
        }
    }

    #[test]
    fn table_footnotes_keep_the_symbol_and_clickable_group_in_both_styles() {
        for marker in ["*", "**", "†"] {
            let block = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: marker.into(),
                    style: TextStyle {
                        link_role: LinkRole::FootnoteReference,
                        footnote_number: 12,
                        ..Default::default()
                    },
                    link: Some(PublicationUrl::parse("chapter.xhtml#legend").unwrap()),
                })],
                style: Default::default(),
                source: None,
            };
            for unified in [true, false] {
                let (text, spans, _, _, citations, _, _) = prepare_inline_content(
                    &block, Rgba::BLACK, &ReaderTypography::default(), 320.0,
                    formula_raster::Fonts::default(), Some(TextContext::Table), unified,
                    false, &[], &mut [], None,
                );
                assert_eq!(text, marker);
                assert_eq!(spans[0].style.baseline, TextBaseline::Normal);
                assert_eq!(spans[0].footnote_reference_group, 0x2000_0000 | 12);
                assert_eq!(citations[0].number, spans[0].footnote_reference_group);
                assert_eq!(citations[0].original, marker);
            }
        }
    }

    #[test]
    fn unified_footnotes_are_numbered_per_paragraph_and_preserve_original_markers() {
        let mut content = Vec::new();
        for index in 0..12 {
            content.push(Inline::Text(TextRun {
                text: " word ".into(),
                style: Default::default(),
                link: None,
            }));
            content.push(Inline::Text(TextRun {
                text: format!("[{}]", index + 40),
                style: TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..Default::default()
                },
                link: Some(PublicationUrl::parse(&format!("chapter.xhtml#note{index}")).unwrap()),
            }));
        }
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content,
            style: Default::default(),
            source: None,
        };
        assert_eq!(paragraph_footnotes(&block).len(), 12);
        for _ in 0..2 {
            let (text, spans, _, _, citations, _, _) = prepare_inline_content(
                &block,
                Rgba::BLACK,
                &ReaderTypography::default(),
                320.0,
                formula_raster::Fonts::default(),
                Some(TextContext::Flow),
                true,
                true,
                &[],
                &mut [],
                None,
            );
            assert_eq!(citations.len(), 12);
            for (index, citation) in citations.iter().enumerate() {
                assert_eq!(
                    text[citation.range.clone()].replace('\u{2060}', ""),
                    (index + 1).to_string()
                );
                assert_eq!(citation.original, format!("[{}]", index + 40));
            }
            assert!(
                spans
                    .iter()
                    .filter(|s| s.footnote_reference_group != 0)
                    .all(|s| s.style.baseline == TextBaseline::Superscript)
            );
        }
    }

    #[test]
    fn focus_footnote_icons_mark_semantic_references_and_legacy_linked_superscripts() {
        let linked_superscript = TextRun {
            text: "1".into(),
            style: TextStyle {
                baseline: TextBaseline::Superscript,
                ..TextStyle::default()
            },
            link: Some(rebook_publication::PublicationUrl::parse("notes.xhtml#note-1").unwrap()),
        };
        let unlinked_superscript = TextRun {
            text: "2".into(),
            style: linked_superscript.style,
            link: None,
        };
        let linked_baseline_text = TextRun {
            text: "3".into(),
            style: TextStyle::default(),
            link: linked_superscript.link.clone(),
        };
        let semantic_baseline_reference = TextRun {
            text: "[4]".into(),
            style: TextStyle {
                link_role: LinkRole::FootnoteReference,
                ..TextStyle::default()
            },
            link: linked_superscript.link.clone(),
        };
        let superscript_backlink = TextRun {
            text: "[5]".into(),
            style: TextStyle {
                baseline: TextBaseline::Superscript,
                link_role: LinkRole::FootnoteBacklink,
                ..TextStyle::default()
            },
            link: Some(rebook_publication::PublicationUrl::parse("chapter.xhtml#ref-5").unwrap()),
        };
        let inline_footnote = TextRun {
            text: "inline note".into(),
            style: TextStyle {
                inline_role: InlineRole::Footnote,
                ..TextStyle::default()
            },
            link: None,
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                Inline::Text(linked_superscript),
                Inline::Text(unlinked_superscript),
                Inline::Text(linked_baseline_text),
                Inline::Text(semantic_baseline_reference),
                Inline::Text(superscript_backlink),
                Inline::Text(inline_footnote),
            ],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };

        let (focus_text, spans, _, _, _, _, _) = prepare_inline_content(
            &block,
            Rgba::BLACK,
            &ReaderTypography::default(),
            320.0,
            formula_raster::Fonts::default(),
            Some(TextContext::Flow),
            false,
            false,
            &[],
            &mut [],
            None,
        );
        assert_eq!(
            spans
                .iter()
                .map(|span| span.footnote_reference_group != 0)
                .collect::<Vec<_>>(),
            [true, false, false, true, false, true]
        );
        assert_eq!(
            focus_text,
            format!(
                "023{}[5]{}",
                footnote_icon_placeholder("[4]"),
                footnote_icon_placeholder("inline note")
            )
        );

        let (classic_text, disabled_spans, _, _, _, _, _) = prepare_inline_content(
            &block,
            Rgba::BLACK,
            &ReaderTypography::default(),
            320.0,
            formula_raster::Fonts::default(),
            None,
            false,
            false,
            &[],
            &mut [],
            None,
        );
        assert!(
            disabled_spans
                .iter()
                .all(|span| span.footnote_reference_group == 0)
        );
        assert_eq!(classic_text, "123[4][5]inline note");
    }

    #[test]
    fn a_split_footnote_marker_reserves_one_indicator_in_either_mode() {
        let href = rebook_publication::PublicationUrl::parse("notes.xhtml#note-4").unwrap();
        let text = |value: &str, baseline, link| Inline::Text(TextRun {
            text: value.to_owned(),
            style: TextStyle { baseline, link_role: LinkRole::FootnoteReference, ..Default::default() },
            link: Some(link),
        });
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                text(" ", TextBaseline::Normal, href.clone()),
                text("[4]", TextBaseline::Superscript, href.clone()),
                text(" ", TextBaseline::Normal, href),
                text(" ", TextBaseline::Normal, rebook_publication::PublicationUrl::parse("notes.xhtml#stray").unwrap()),
            ],
            style: Default::default(),
            source: None,
        };
        for unified in [false, true] {
            let (value, spans, _, _, _, _, _) = prepare_inline_content(
                &block, Rgba::BLACK, &ReaderTypography::default(), 320.0,
                formula_raster::Fonts::default(), Some(TextContext::Flow), unified, false, &[], &mut [], None,
            );
            assert_eq!(spans.iter().filter(|span| span.footnote_reference_group != 0).count(), 1);
            assert_eq!(value.chars().count(), 6);
        }
    }

    #[test]
    fn focus_footnote_icon_never_becomes_an_orphan_last_line() {
        const CJK: &[u8] = include_bytes!("../../../assets/fonts/LXGWWenKaiGBScreen.ttf");
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(CJK))]);
        let body = "你继续读下去，因为他已答应你一个“奇妙”的故事。你在开头的几行里就觉得你是在一位实事求是的人的面前。你知道他是当真的，他会是一个言而有信的人。某件“奇妙”的事情将会来自这个人准备述说的故事。";
        for strategy in [LineBreakStrategy::Optimized, LineBreakStrategy::Greedy] {
            for marker in ["1", "[12]", "【3】"] {
                let block = TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![
                        Inline::Text(TextRun {
                            text: body.into(),
                            style: TextStyle::default(),
                            link: None,
                        }),
                        Inline::Text(TextRun {
                            text: marker.into(),
                            style: TextStyle {
                                link_role: LinkRole::FootnoteReference,
                                baseline: TextBaseline::Superscript,
                                ..TextStyle::default()
                            },
                            link: Some(PublicationUrl::parse("notes.xhtml#note").unwrap()),
                        }),
                    ],
                    style: BlockStyle::default(),
                    source: None,
                };
                let style = ReaderStyle {
                    focus_footnote_icons: true,
                    writing_system: WritingSystem::Cjk,
                    typesetting: ReaderTypesetting {
                        line_break_strategy: strategy,
                        ..ReaderTypesetting::unified()
                    },
                    ..ReaderStyle::default()
                };
                for width in (160..640).step_by(9) {
                    let prepared =
                        engine.shape_text_with_min_width(&block, &style, width as f32, 1.0);
                    assert_eq!(
                        prepared.text.chars().count(),
                        body.chars().count() + marker.chars().count()
                    );
                    let last = prepared.layout.lines().last().unwrap();
                    assert!(
                        last.runs().any(|run| run.clusters().any(|cluster| {
                            !cluster.style().brush.footnote_reference
                                && prepared.text[cluster.text_range()]
                                    .chars()
                                    .any(|c| !c.is_whitespace() && !matches!(c, '。' | '”'))
                        })),
                        "orphan footnote: strategy={strategy:?}, width={width}, marker={marker}"
                    );
                }
            }
        }
    }

    #[test]
    fn mixed_inline_images_fit_line_bounds_and_do_not_overlap_following_lines() {
        let mut engine = LayoutEngine::new();
        let text = |value: &str| {
            Inline::Text(TextRun {
                text: value.into(),
                style: Default::default(),
                link: None,
            })
        };
        for alignment in [
            InlineImageAlignment::Baseline,
            InlineImageAlignment::Middle,
            InlineImageAlignment::TextTop,
            InlineImageAlignment::TextBottom,
            InlineImageAlignment::Super,
            InlineImageAlignment::Sub,
        ] {
            for size in [18.0, 32.0] {
                for width in [180.0, 480.0] {
                    let image = Inline::Image(Box::new(rebook_publication::InlineImageRun {
                        image: ImageBlock {
                            decoration: None,
                            ocr_text: None,
                            formula_image: false,
                            formula: None,
                            href: PublicationUrl::parse("image.png").unwrap(),
                            alt: String::new(),
                            style: Default::default(),
                            source: None,
                            text_layer: None,
                        },
                        size_scale: 1.0,
                        intrinsic_sizing: true,
                        vertical_align: alignment,
                        presentation: false,
                    }));
                    let block = TextBlock {
                        kind: TextBlockKind::Paragraph,
                        content: vec![
                            text("Before "),
                            image.clone(),
                            text(" beside "),
                            image,
                            text(
                                " after the image and more ordinary prose wrapping onto the following line.",
                            ),
                            Inline::Break,
                            text("A sentence after an explicit break."),
                        ],
                        style: Default::default(),
                        source: None,
                    };
                    let raster = RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 40,
                        height: 80,
                        pixels: vec![255; 40 * 80 * 4].into(),
                    };
                    let mut style = ReaderStyle::default();
                    style.typography.font_size = size;
                    let prepared = engine.shape_text_with_min_width_and_rasters(
                        &block,
                        &style,
                        width,
                        1.0,
                        &[
                            None,
                            Some(raster.clone()),
                            None,
                            Some(raster),
                            None,
                            None,
                            None,
                        ],
                    );
                    assert_eq!(prepared.inline_images.len(), 2);
                    for (index, line) in prepared.layout.lines().enumerate() {
                        let m = line.metrics();
                        let bottom = m.block_max_coord.max(m.block_min_coord + m.line_height);
                        for item in line.items() {
                            if let crate::text_layout::PositionedLayoutItem::InlineBox(item) = item
                            {
                                let image = prepared
                                    .inline_images
                                    .iter()
                                    .find(|image| image.id == item.id)
                                    .unwrap();
                                let top = item.y + image.offset_y;
                                assert!(top >= m.block_min_coord - 0.01);
                                assert!(
                                    top + image.height <= bottom + 0.01,
                                    "overflow: {alignment:?}, size={size}, width={width}"
                                );
                                if let Some(next) = prepared.layout.get(index + 1) {
                                    assert!(
                                        top + image.height <= next.metrics().block_min_coord + 0.01
                                    );
                                }
                            }
                        }
                    }
                    let mut again = (*prepared.layout).clone();
                    again.break_all_lines(Some(prepared.available_width));
                    again.align(Alignment::Start, AlignmentOptions::default());
                    assert!(
                        (again.height() - prepared.layout.height()).abs() < 0.01,
                        "must be idempotent"
                    );
                }
            }
        }
    }

    #[test]
    fn prepares_semantic_inline_images_at_their_text_position() {
        let block = TextBlock {
            kind: TextBlockKind::Heading(1),
            content: vec![
                Inline::Image(Box::new(rebook_publication::InlineImageRun {
                    image: ImageBlock {
                        decoration: None,
                        ocr_text: None,
                        formula_image: false,
                        formula: None,
                        href: PublicationUrl::parse("images/chapter-icon.jpg").unwrap(),
                        alt: String::new(),
                        style: ImageStyle::default(),
                        source: None,
                        text_layer: None,
                    },
                    size_scale: 1.0,
                    intrinsic_sizing: false,
                    vertical_align: InlineImageAlignment::Middle,
                    presentation: true,
                })),
                Inline::Text(TextRun {
                    text: "Chapter title".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
            ],
            style: BlockStyle::default(),
            source: None,
        };
        let raster = RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: 200,
            height: 100,
            pixels: vec![0; 200 * 100 * 4].into(),
        };
        let typography = ReaderTypography::default();

        let (text, _, images, _, _, _, _) = prepare_inline_content(
            &block,
            Rgba::BLACK,
            &typography,
            320.0,
            formula_raster::Fonts::default(),
            None,
            false,
            false,
            &[Some(raster), None],
            &mut [],
            None,
        );

        assert_eq!(text, "Chapter title");
        let [image] = images.as_slice() else {
            panic!("expected one prepared inline image");
        };
        assert_eq!(image.index, 0);
        assert!((image.height - typography.font_size).abs() < f32::EPSILON);
        assert!((image.width - typography.font_size * 2.0).abs() < f32::EPSILON);
        assert!(image.offset_y > 0.0);
    }

    #[test]
    fn scales_unstyled_inline_images_from_intrinsic_css_pixels() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Image(Box::new(
                rebook_publication::InlineImageRun {
                    image: ImageBlock {
                        decoration: None,
                        ocr_text: None,
                        formula_image: false,
                        formula: None,
                        href: PublicationUrl::parse("images/pi.jpg").unwrap(),
                        alt: "Image".into(),
                        style: ImageStyle::default(),
                        source: None,
                        text_layer: None,
                    },
                    size_scale: 1.0,
                    intrinsic_sizing: true,
                    vertical_align: InlineImageAlignment::Middle,
                    presentation: false,
                },
            ))],
            style: BlockStyle::default(),
            source: None,
        };
        let raster = RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: 12,
            height: 12,
            pixels: vec![0; 12 * 12 * 4].into(),
        };
        let typography = ReaderTypography::default();

        let (_, _, images, _, _, _, _) = prepare_inline_content(
            &block,
            Rgba::BLACK,
            &typography,
            320.0,
            formula_raster::Fonts::default(),
            None,
            false,
            false,
            &[Some(raster)],
            &mut [],
            None,
        );

        let [image] = images.as_slice() else {
            panic!("expected one prepared inline image");
        };
        let expected = typography.font_size * 12.0 / 16.0;
        assert!((image.height - expected).abs() < f32::EPSILON);
        assert!((image.width - expected).abs() < f32::EPSILON);
        assert!(image.offset_y > 0.0);
        assert!(image.offset_y < image.height * 0.5);
        let visual_center_from_baseline = -image.box_height + image.offset_y + image.height * 0.5;
        assert!((visual_center_from_baseline + typography.font_size * 0.3).abs() < f32::EPSILON);
    }

    #[test]
    fn inferred_image_marker_uses_the_unified_bullet_and_hanging_indent() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem { ordered: false, ordinal: 1, depth: 0, marker_visible: false },
            content: vec![
                Inline::Image(Box::new(rebook_publication::InlineImageRun {
                    image: ImageBlock { decoration: None, ocr_text: None, formula_image: false, formula: None,
                        href: PublicationUrl::parse("images/diamond.gif").unwrap(), alt: "image".into(),
                        style: ImageStyle::default(), source: None, text_layer: None },
                    size_scale: 1.0, intrinsic_sizing: true,
                    vertical_align: InlineImageAlignment::Middle, presentation: false,
                })),
                Inline::Text(TextRun { text: "\u{00a0}A large general corpus for developing the static initial language model. This could be any static language model previously presented.".into(), style: TextStyle::default(), link: None }),
            ],
            style: BlockStyle { authored_list_marker: Some(1), ..Default::default() }, source: None,
        };
        let raster = RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: 9,
            height: 10,
            pixels: vec![0; 9 * 10 * 4].into(),
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let mut engine = LayoutEngine::new();
        let prepared = engine.shape_text_with_sources(
            &block,
            &style,
            300.0,
            40.0,
            &[Some(raster), None],
            vec![],
            true,
            None,
            TextContext::Flow,
        );
        assert!(prepared.layout.len() > 1);
        assert!(prepared.inline_images.is_empty());
        assert!(prepared.text.starts_with("•\u{00a0}\u{2060}A large"));
        assert_eq!(prepared.source_text_start, "•\u{00a0}".len());
        let advance = engine.measure_list_marker_width(
                "•\u{00a0}",
                &style.typography.default_stack(),
                &style.typography,
            );
        assert!((prepared.layout.get(1).unwrap().metrics().offset - advance).abs() < 0.01);
    }

    #[test]
    fn quote_accent_tracks_the_reader_foreground_theme() {
        assert_eq!(
            quote_accent_for_foreground(Rgba::BLACK),
            LIGHT_QUOTE_ACCENT_COLOR
        );
        assert_eq!(
            quote_accent_for_foreground(Rgba {
                red: 232,
                green: 230,
                blue: 225,
                alpha: 255,
            }),
            DARK_QUOTE_ACCENT_COLOR
        );
    }

    #[test]
    fn sentence_justification_preserves_subparagraph_indents_and_gaps() {
        let sentence = "威斯康星大学麦迪逊分校的比较心理学家哈里·哈洛（Harry Harlow）进行了一项臭名昭著的实验。";
        let run = Inline::Text(TextRun {
            text: sentence.into(),
            style: TextStyle::default(),
            link: None,
        });
        let mut block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![run.clone(), Inline::Break, run],
            style: rebook_publication::BlockStyle {
                indent: 32.0,
                sentence_indents: true,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle::default();
        let mut engine = LayoutEngine::new();
        let natural = engine.shape_text(&block, &style, 400.0);
        block.style.align = TextAlignment::Justify;
        let justified = engine.shape_text(&block, &style, 400.0);
        assert_eq!(natural.layout.len(), justified.layout.len());
        assert_eq!(natural.text, justified.text);
        for (before, after) in natural.layout.lines().zip(justified.layout.lines()) {
            assert_eq!(before.text_range(), after.text_range());
            assert_eq!(before.break_reason(), after.break_reason());
            assert!((before.metrics().offset - after.metrics().offset).abs() < 0.01);
            assert!((before.metrics().line_height - after.metrics().line_height).abs() < 0.01);
            if matches!(
                after.break_reason(),
                parley::layout::BreakReason::None | parley::layout::BreakReason::Explicit
            ) {
                assert!((before.metrics().advance - after.metrics().advance).abs() < 0.01);
            } else {
                assert!(
                    (linebreak::parley::positioned_line_content_end(after) - 400.0).abs() < 0.1
                );
            }
        }
    }

    #[test]
    fn sentence_split_keeps_optimized_english_hyphenation() {
        let sentences=["A short opening sentence. ",
            "Extraordinary typographical considerations improve international readability and representation. ",
            "Characteristically complicated terminology benefits from professionally balanced typography.",
        ];
        let mut block=TextBlock {
            kind:TextBlockKind::Paragraph,
            content:sentences.iter().enumerate().flat_map(|(i,s)| {
                let mut items=Vec::new();if i>0 {items.push(Inline::Break);}
                items.push(Inline::Text(TextRun {text:(*s).into(),style:TextStyle {
                    language:rebook_publication::TextLanguage::EnglishUs,
                    hyphenation:rebook_publication::HyphenationMode::Auto,..Default::default()
                },link:None,
                    }));items
            }).collect(),
            style:BlockStyle {sentence_indents:true,preserve_sentence_prefix:true,indent:24.0,..Default::default()},
            source:None,
        };
        let style=ReaderStyle {typesetting:ReaderTypesetting::unified(),..Default::default()};
        let mut engine=LayoutEngine::new();
        let mut found=false;
        for width in (120..300).step_by(10) {
            let shaped=engine.shape_text(&block,&style,width as f32);
            assert_eq!(shaped.text.replace('\n',""),sentences.concat());
            assert_eq!(shaped.layout.lines().filter(|l|l.break_reason()==parley::layout::BreakReason::Explicit).count(),2);
            for hyphen in shaped.hyphens.iter() {
                assert_ne!(shaped.layout.get(hyphen.line_index).unwrap().break_reason(),parley::layout::BreakReason::Explicit);
            }
            found|=!shaped.hyphens.is_empty();
        }
        assert!(found,"each sentence must retain dictionary hyphenation instead of falling back to greedy wrapping");
        block.style.preserve_sentence_prefix=false;
        assert!(engine.shape_text(&block,&style,180.0).layout.len()>3);
    }

    #[test]
    fn sentence_split_preserves_leading_sentence_glyph_positions() {
        const CJK: &[u8] = include_bytes!("../../../assets/fonts/LXGWWenKaiGBScreen.ttf");
        const LATIN: &[u8] = include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf");
        let mut engine = LayoutEngine::with_fonts([
            ReaderFontBlob::new(Arc::new(CJK)),
            ReaderFontBlob::new(Arc::new(LATIN)),
        ]);
        let first = "为了“精确”不惜牺牲其他美德，这种译者，在潜意识里认为外文优于中文，因为外文比中文“精确”。";
        let rest = "这种译者面对“优越”而“精确”的外文，诚惶诚恐，亦步亦趋，深恐译漏了一个冠词、代名词、复数、被动的语气，或是调换了名词和动词的位置。用英文说，就成了 A soldier be loyal to his country。";
        let run = |text: String| {
            Inline::Text(TextRun {
                text,
                style: TextStyle::default(),
                link: None,
            })
        };
        let before = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![run(format!("{first}{rest}"))],
            style: BlockStyle {
                align: TextAlignment::Justify,
                indent: 40.0,
                line_height: 1.7,
                ..Default::default()
            },
            source: None,
        };
        let mut after = before.clone();
        after.content = vec![run(first.into()), Inline::Break, run(rest.into())];
        after.style.sentence_indents = true;
        after.style.preserve_sentence_prefix = true;
        let style = ReaderStyle {
            writing_system: WritingSystem::Cjk,
            typography: ReaderTypography {
                font_size: 20.0,
                ..Default::default()
            },
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        let positions = |prepared: &PreparedText| {
            let mut result = Vec::new();
            for line in prepared.layout.lines() {
                let mut x = line.metrics().offset;
                for run in line.runs() {
                    for cluster in run.clusters() {
                        if cluster.text_range().end <= first.len() {
                            result.push((cluster.text_range(), x, line.metrics().baseline));
                        }
                        x += cluster.advance();
                    }
                }
            }
            result
        };
        for width in [320.0, 480.0, 650.0, 800.0] {
            let original = engine.shape_text_with_min_width(&before, &style, width, 1.0);
            let split = engine.shape_text_with_min_width(&after, &style, width, 1.0);
            let old = positions(&original);
            let new = positions(&split);
            assert_eq!(old.len(), new.len());
            let y_delta = new[0].2 - old[0].2;
            for (old, new) in old.iter().zip(&new) {
                assert_eq!(old.0, new.0);
                assert!(
                    (old.1 - new.1).abs() < 0.02,
                    "horizontal drift at width {width}: {old:?} -> {new:?}"
                );
                assert!(
                    (old.2 - new.2 + y_delta).abs() < 0.02,
                    "baseline drift at width {width}: {old:?} -> {new:?}"
                );
            }
            let continuation = split
                .layout
                .lines()
                .find(|line| line.text_range().start == first.len() + 1)
                .unwrap();
            assert!((continuation.metrics().offset - 40.0).abs() < 0.02);
        }
        after.style.align = TextAlignment::Center;
        let mut centered = after.clone();
        centered.style.preserve_sentence_prefix = false;
        let actual = engine.shape_text_with_min_width(&after, &style, 650.0, 1.0);
        let expected = engine.shape_text_with_min_width(&centered, &style, 650.0, 1.0);
        assert_eq!(actual.layout.len(), expected.layout.len());
        for (actual, expected) in actual.layout.lines().zip(expected.layout.lines()) {
            assert_eq!(actual.text_range(), expected.text_range());
            assert!((actual.metrics().offset - expected.metrics().offset).abs() < 0.01);
        }
    }

    #[test]
    fn semantic_subparagraph_break_uses_normal_line_height() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                Inline::Text(TextRun {
                    text: "First sentence.".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
                Inline::Break,
                Inline::Text(TextRun {
                    text: "Second sentence.".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
            ],
            style: rebook_publication::BlockStyle {
                indent: 24.0,
                line_height: 1.5,
                sentence_indents: true,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle::default();
        let prepared = LayoutEngine::new().shape_text(&block, &style, 400.0);

        assert_eq!(prepared.layout.len(), 2);
        assert!(!prepared.text.contains('\u{2060}'));
        assert!((prepared.layout.get(0).unwrap().metrics().offset - 24.0).abs() < 0.01);
        assert!((prepared.layout.get(1).unwrap().metrics().offset - 24.0).abs() < 0.01);
        let body_line_height = prepared.layout.get(0).unwrap().metrics().line_height;
        let next_line_height = prepared.layout.get(1).unwrap().metrics().line_height;
        assert!(
            (body_line_height - style.typography.font_size * 1.5).abs() < 0.5,
            "expected the preceding line to keep the 1.5em body line height, got {body_line_height}"
        );
        assert!(
            (next_line_height - body_line_height).abs() < 0.01,
            "sentence break must preserve normal line height, got {next_line_height}"
        );
    }

    #[test]
    fn inferred_headings_do_not_change_book_mode_after_switching_styles() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("authored-roles").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![],
                table_of_contents: vec![],
            },
        };
        let mut engine = LayoutEngine::new();
        let mut render = |block: &TextBlock, typesetting| {
            let style = ReaderStyle { typesetting, ..Default::default() };
            let result = engine.layout_blocks(
                &source, &[Block::Text(block.clone())],
                LayoutViewport::new(600, 600).unwrap(), &style,
            ).unwrap();
            result.pages.iter().flat_map(|p| &p.items).find_map(|item| {
                let PageItem::Text(t) = item else { return None };
                Some((t.origin_x, t.origin_y, t.layout.width(), t.layout.height()))
            }).unwrap()
        };
        for kind in [TextBlockKind::Paragraph, TextBlockKind::Heading(1)] {
            let mut block = TextBlock {
                kind,
                content: vec![Inline::Text(TextRun {
                    text: "Original title".into(), link: None,
                    style: TextStyle { size_scale: 1.85, ..Default::default() },
                })],
                style: rebook_publication::BlockStyle { margin_before: 12.0, indent: 30.0, ..Default::default() },
                source: None,
            };
            let original = render(&block, ReaderTypesetting::default());
            block.set_unified_heading(TextBlockKind::Heading(2));
            block.set_unified_heading(TextBlockKind::Heading(3));
            assert_ne!(original, render(&block, ReaderTypesetting::unified()));
            assert_eq!(original, render(&block, ReaderTypesetting::default()));
        }
    }

    #[test]
    fn unified_typesetting_replaces_authored_heading_metrics() {
        let block = TextBlock {
            kind: TextBlockKind::Heading(2),
            content: vec![Inline::Text(TextRun {
                text: "Heading".into(),
                style: TextStyle {
                    size_scale: 2.8,
                    italic: true,
                    ..TextStyle::default()
                },
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                align: TextAlignment::Center,
                authored_alignment: Some(TextAlignment::Center),
                margin_before: 40.0,
                margin_after: 50.0,
                indent: 20.0,
                line_height: 0.8,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert_eq!(resolved.style.align, TextAlignment::Start);
        assert!(resolved.style.margin_before.abs() < 0.001);
        assert!((resolved.style.margin_after - 14.0).abs() < 0.001);
        assert!(resolved.style.indent.abs() < 0.001);
        assert!((resolved.style.line_height - 1.15).abs() < 0.001);
        let Inline::Text(run) = &resolved.content[0] else {
            panic!("expected text run");
        };
        assert!((run.style.size_scale - 1.432).abs() < 0.001);
        assert!(run.style.bold);
        assert!(!run.style.italic);
    }

    #[test]
    fn unified_wrapped_headings_use_the_displayed_script_and_keep_the_trailing_gap() {
        let style = ReaderStyle {
            // Either a heading in another language or a translation can
            // differ from the book's declared language.
            writing_system: WritingSystem::Cjk,
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let mut engine = LayoutEngine::new();
        for (title, leading) in [
            ("Élévation des idées et mémoire", 1.15),
            ("AI時代のデータと記憶を読み解く", 1.20),
        ] {
            let block = TextBlock {
                kind: TextBlockKind::Heading(1),
                content: vec![Inline::Text(TextRun {
                    text: title.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle {
                    hard_break_after: true,
                    ..BlockStyle::default()
                },
                source: None,
            };
            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            assert_eq!(resolved.style.line_height, leading);
            assert!((resolved.style.margin_after - 40.0).abs() < 0.01);

            let prepared = engine.shape_text(&resolved, &style, 190.0);
            assert!(prepared.layout.len() >= 2);
            let line_height = style.typography.font_size * style.typesetting.heading_scale * leading;
            let first = prepared.layout.get(0).unwrap().metrics().baseline;
            let second = prepared.layout.get(1).unwrap().metrics().baseline;
            assert!((second - first - line_height).abs() < 0.5);

            let mut book_style = style.clone();
            book_style.typesetting.mode = TypesettingMode::Book;
            assert_eq!(
                resolve_text_block(&block, &book_style, TextContext::Flow).style.line_height,
                block.style.line_height
            );
        }
    }

    #[test]
    fn unified_heading_with_ruby_retains_annotation_room() {
        let text = |value: &str| TextRun {
            text: value.into(),
            style: TextStyle::default(),
            link: None,
        };
        let block = TextBlock {
            kind: TextBlockKind::Heading(1),
            content: vec![Inline::Ruby(Box::new(rebook_publication::RubyRun {
                base: vec![text("漢字")],
                annotation: vec![text("かんじ")],
                below: false,
            }))],
            style: BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert_eq!(resolved.style.line_height, UNIFIED_HEADING_LINE_HEIGHT);
        let shaped = LayoutEngine::new().shape_text(&resolved, &style, 190.0);
        assert_eq!(shaped.ruby.len(), 1);
    }

    #[test]
    fn translated_prose_uses_display_language_line_height() {
        let mut block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "译文 translated text".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: None,
        };
        let mut style = ReaderStyle {
            writing_system: WritingSystem::Latin,
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        assert!(
            (resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .line_height
                - 1.4)
                .abs()
                < 0.001
        );
        if let Inline::Text(run) = &mut block.content[0] {
            run.style.display_writing_system = Some(WritingSystem::Cjk);
        }
        assert!(
            (resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .line_height
                - 1.7)
                .abs()
                < 0.001
        );
        block.kind = TextBlockKind::Caption;
        assert!(
            (resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .line_height
                - 1.4)
                .abs()
                < 0.001
        );
        style.typesetting.mode = TypesettingMode::Book;
        assert_eq!(
            resolve_text_block(&block, &style, TextContext::Flow).as_ref(),
            &block
        );
    }

    #[test]
    fn unified_heading_ordinal_and_title_use_the_same_size() {
        let text_block = |kind| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: "Heading".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let ordinal = text_block(TextBlockKind::HeadingOrdinal(2));
        let title = text_block(TextBlockKind::Heading(2));

        let ordinal = resolve_text_block(&ordinal, &style, TextContext::Flow);
        let title = resolve_text_block(&title, &style, TextContext::Flow);
        let Inline::Text(ordinal_run) = &ordinal.content[0] else {
            panic!("expected ordinal text run");
        };
        let Inline::Text(title_run) = &title.content[0] else {
            panic!("expected title text run");
        };
        assert_eq!(ordinal_run.style.size_scale, title_run.style.size_scale);
        assert!(ordinal.style.margin_after < title.style.margin_after);
        assert!(ordinal_run.style.bold);
        assert!(!ordinal_run.style.italic);
    }

    #[test]
    fn unified_captions_clear_authored_emphasis_and_only_bold_numbered_labels() {
        let block = TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![Inline::Text(TextRun {
                text: "Figure 1. Authored emphasis and citation.".into(),
                style: TextStyle {
                    bold: true,
                    italic: true,
                    emphasis: true,
                    alternate_voice: true,
                    citation: true,
                    underline: true,
                    ..TextStyle::default()
                },
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let classic = ReaderStyle::default();
        let unified = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let classic = resolve_text_block(&block, &classic, TextContext::Flow);
        let unified = resolve_text_block(&block, &unified, TextContext::Flow);
        let Inline::Text(classic_run) = &classic.content[0] else {
            panic!("expected classic caption text");
        };
        let Inline::Text(unified_run) = &unified.content[0] else {
            panic!("expected unified caption text");
        };
        assert!(classic_run.style.bold);
        assert!(classic_run.style.italic);
        assert!(classic_run.style.underline);
        assert!(unified_run.style.bold);
        assert_eq!(
            unified
                .content
                .iter()
                .flat_map(Inline::text_runs)
                .filter(|run| run.style.bold)
                .map(|run| run.text.as_str())
                .collect::<String>(),
            "Figure 1"
        );
        for run in unified.content.iter().flat_map(Inline::text_runs) {
            assert!(!run.style.italic);
            assert!(!run.style.underline);
            assert!(!run.style.emphasis);
            assert!(!run.style.alternate_voice);
            assert!(!run.style.citation);
        }
    }

    #[test]
    fn unified_typesetting_justifies_latin_paragraphs_and_list_items() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for kind in [
            TextBlockKind::Paragraph,
            TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            },
        ] {
            let block = TextBlock {
                kind,
                content: vec![Inline::Text(TextRun {
                    text: "Unified prose".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle {
                    align: TextAlignment::End,
                    ..rebook_publication::BlockStyle::default()
                },
                source: None,
            };

            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            assert_eq!(resolved.style.align, TextAlignment::Justify);
        }
    }

    #[test]
    fn authored_group_alignment_survives_ai_quote_and_attribution_alignment() {
        let style=ReaderStyle {typesetting:ReaderTypesetting::unified(),..Default::default()};
        for kind in [TextBlockKind::Paragraph,TextBlockKind::Blockquote,TextBlockKind::QuoteAttribution,
        ] {
            for alignment in [TextAlignment::Center,TextAlignment::End] {
                let block=TextBlock {kind,content:vec![],source:None,style:rebook_publication::BlockStyle {
                    paragraph_group:Some(7),authored_alignment:Some(alignment),semantic_alignment:Some(TextAlignment::Start),indent:32.0,..Default::default()
                },
                };
                let resolved=resolve_text_block(&block,&style,TextContext::Flow);
                assert_eq!(resolved.style.align,alignment,"{kind:?}");
                assert_eq!(resolved.style.indent,0.0);
            }
        }
    }

    #[test]
    fn unified_typesetting_ignores_authored_start_alignment_for_paragraphs() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for (alignment, expected) in [
            (TextAlignment::Start, TextAlignment::Justify),
            (TextAlignment::Center, TextAlignment::Center),
            (TextAlignment::End, TextAlignment::End),
            (TextAlignment::Justify, TextAlignment::Justify),
        ] {
            let block = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "作者声明的正文对齐".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle {
                    align: alignment,
                    authored_alignment: Some(alignment),
                    ..rebook_publication::BlockStyle::default()
                },
                source: None,
            };

            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            assert_eq!(resolved.style.align, expected);
        }

        let list_item = TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            },
            content: vec![Inline::Text(TextRun {
                text: "Unified list prose".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                align: TextAlignment::End,
                authored_alignment: Some(TextAlignment::End),
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };

        let resolved = resolve_text_block(&list_item, &style, TextContext::Flow);
        assert_eq!(resolved.style.align, TextAlignment::Justify);
    }

    #[test]
    fn unified_typesetting_justifies_cjk_and_nbsp_paragraphs_but_not_lists() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let cases = [
            (TextBlockKind::Paragraph, "2015年，Dark Reading报道"),
            (
                TextBlockKind::ListItem {
                    ordered: true,
                    ordinal: 1,
                    depth: 0,
                    marker_visible: true,
                },
                "攻击者调查了几个目标",
            ),
            (TextBlockKind::Paragraph, "Dark\u{00a0}Reading report"),
        ];

        for (kind, text) in cases {
            let expected = if kind == TextBlockKind::Paragraph {
                TextAlignment::Justify
            } else {
                TextAlignment::Start
            };
            let block = TextBlock {
                kind,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            };

            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            assert_eq!(resolved.style.align, expected, "{text}");
        }
    }

    #[test]
    fn book_typesetting_preserves_authored_metrics() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "Body".into(),
                style: TextStyle {
                    size_scale: 1.35,
                    ..TextStyle::default()
                },
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                margin_after: 23.0,
                line_height: 1.25,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };

        let resolved = resolve_text_block(&block, &ReaderStyle::default(), TextContext::Flow);
        assert_eq!(resolved.as_ref(), &block);
    }

    #[test]
    fn structural_break_after_survives_unified_and_book_typesetting() {
        let normal = TextBlock {
            kind: TextBlockKind::Blockquote,
            content: vec![Inline::Text(TextRun {
                text: "First stanza".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                margin_after: 6.0,
                line_height: 1.3,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let mut separated = normal.clone();
        separated.style.hard_break_after = true;
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let normal_unified = resolve_text_block(&normal, &style, TextContext::Flow);
        let separated_unified = resolve_text_block(&separated, &style, TextContext::Flow);
        assert!(
            (separated_unified.style.margin_after
                - normal_unified.style.margin_after
                - style.typography.font_size * style.typesetting.body_line_height)
                .abs()
                < 0.001
        );

        style.typesetting.mode = TypesettingMode::Book;
        let normal_book = resolve_text_block(&normal, &style, TextContext::Flow);
        let separated_book = resolve_text_block(&separated, &style, TextContext::Flow);
        assert!(
            (separated_book.style.margin_after
                - normal_book.style.margin_after
                - style.typography.font_size * separated.style.line_height)
                .abs()
                < 0.001
        );
    }

    #[test]
    fn reader_typesetting_normalizes_persisted_values() {
        let mut typesetting = ReaderTypesetting {
            quote_style: QuoteStyle::Accent,
            fit_block_images: false,
            mode: TypesettingMode::Unified,
            line_break_strategy: LineBreakStrategy::Greedy,
            heading_scale: f32::NAN,
            body_line_height: 9.0,
            paragraph_indent_mode: ParagraphIndentMode::Custom,
            paragraph_indent_em: 8.0,
            paragraph_gap_em: -1.0,
            heading_body_gap_em: 4.0,
            media_gap_em: 0.1,
            caption_font_scale: 0.1,
            caption_gap_em: 4.0,
            list_indent_em: 8.0,
            table_font_scale: 0.1,
            table_line_height: f32::INFINITY,
            table_cell_padding_em: 2.0,
        };
        typesetting.normalize();
        assert!((typesetting.heading_scale - 1.6).abs() < 0.001);
        assert!((typesetting.body_line_height - 2.4).abs() < 0.001);
        assert!((typesetting.paragraph_indent_em - 4.0).abs() < 0.001);
        assert!(typesetting.paragraph_gap_em.abs() < 0.001);
        assert!((typesetting.heading_body_gap_em - 2.0).abs() < 0.001);
        assert!((typesetting.media_gap_em - 0.5).abs() < 0.001);
        assert!((typesetting.caption_font_scale - 0.7).abs() < 0.001);
        assert!((typesetting.caption_gap_em - 1.0).abs() < 0.001);
        assert!((typesetting.list_indent_em - 3.0).abs() < 0.001);
        assert!((typesetting.table_font_scale - 0.7).abs() < 0.001);
        assert!((typesetting.table_line_height - 1.45).abs() < 0.001);
        assert!((typesetting.table_cell_padding_em - 1.0).abs() < 0.001);
    }

    #[test]
    fn unified_typesetting_enables_optimized_line_breaking() {
        assert_eq!(
            ReaderTypesetting::default().line_break_strategy,
            LineBreakStrategy::Greedy
        );
        assert_eq!(
            ReaderTypesetting::unified().line_break_strategy,
            LineBreakStrategy::Optimized
        );
    }

    #[test]
    fn adaptive_table_widths_preserve_the_available_measure() {
        let widths = fit_adaptive_column_widths(&[50.0, 200.0], &[40.0, 40.0], 300.0);
        assert_eq!(widths.len(), 2);
        assert!(widths[0] < widths[1]);
        assert!((widths.iter().sum::<f32>() - 250.0).abs() < 0.001);
        assert!(widths.iter().all(|width| *width >= 40.0));
        let cramped = fit_adaptive_column_widths(&[300.0, 300.0], &[80.0, 160.0], 200.0);
        assert!(cramped[1] > cramped[0]);
        assert!((cramped.iter().sum::<f32>() - 200.0).abs() < 0.001);
    }

    #[test]
    fn unified_tables_use_ordinary_breaks_even_when_body_optimization_is_enabled() {
        let source = EmptySource::new("table-ordinary-breaks");
        let mut engine = LayoutEngine::new();
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let mut body_style = style.clone();
        body_style.typesetting.line_break_strategy = LineBreakStrategy::Greedy;
        for alignment in [TextAlignment::Start, TextAlignment::Justify] {
            let cell = TableCell {
                text: TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(TextRun {
                        text: "The skin needs added water and oil to protect it from dry air and wind.".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: BlockStyle::default(),
                    source: None,
                },
                authored_alignment: Some(alignment),
                column_span: 1,
                row_span: 1,
                header: false,
            };
            let table = TableBlock {
                visualization: None,
                before: Vec::new(),
                after: Vec::new(),
                rows: vec![TableRow { cells: vec![cell] }],
                source: None,
            };
            for width in [110.0, 180.0, 260.0] {
                let prepared = engine.shape_table(&source, &table, &style, width).unwrap();
                let actual = &prepared.cells[0].text;
                let mut ordinary = resolve_text_block(
                    &table_cell_text_block(&table.rows[0].cells[0]),
                    &style,
                    TextContext::Table,
                )
                .into_owned();
                ordinary.style.align = TextAlignment::Start;
                let expected = engine.shape_text_with_min_width(
                    &ordinary,
                    &body_style,
                    (prepared.column_widths[0] - prepared.cell_padding * 2.0).max(20.0),
                    8.0,
                );
                assert!(
                    actual.hyphens.is_empty(),
                    "tables must not invent discretionary hyphens"
                );
                let ranges = |text: &PreparedText| {
                    text.layout
                        .lines()
                        .map(|line| line.text_range())
                        .collect::<Vec<_>>()
                };
                assert_eq!(ranges(actual), ranges(&expected));
            }
        }
    }

    #[test]
    fn unified_table_preserves_authored_alignment_and_centers_unspecified_cells() {
        let cell = |authored_alignment| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "Same content".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            },
            authored_alignment,
            column_span: 1,
            row_span: 1,
            header: false,
        };
        let table = TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            rows: vec![TableRow {
                cells: vec![cell(None), cell(Some(TextAlignment::Start))],
            }],
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let table = LayoutEngine::new()
            .shape_table(&EmptySource::new("table-alignment"), &table, &style, 500.0)
            .unwrap();
        let centered_offset = table.cells[0]
            .text
            .layout
            .get(0)
            .expect("default cell should contain text")
            .metrics()
            .offset;
        let authored_offset = table.cells[1]
            .text
            .layout
            .get(0)
            .expect("authored cell should contain text")
            .metrics()
            .offset;

        assert!(
            centered_offset > 0.0,
            "unspecified cells should be centered"
        );
        assert!(
            authored_offset.abs() < 0.001,
            "authored left alignment should be preserved"
        );
    }

    #[test]
    fn unified_variable_bit_codes_align_without_reclassifying_ids_or_fixed_width_codes() {
        let cell = |s: &str, header, authored_alignment| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: s.into(),
                    style: Default::default(),
                    link: None,
                })],
                style: Default::default(),
                source: None,
            },
            header,
            authored_alignment,
            column_span: 1,
            row_span: 1,
        };
        let source = EmptySource::new("bit-code-alignments");
        let mut engine = LayoutEngine::new();
        let bits = ["11", "00", "011", "101", "0100", "0101"];
        for (context, label, values, unified, right) in [
            ("Count", "Code", bits, true, true),
            ("Count", "Code", bits, false, false),
            ("Count", "ID", bits, true, false),
            ("Item", "Code", bits, true, false),
            (
                "Count",
                "Code",
                ["11", "00", "10", "01", "00", "11"],
                true,
                false,
            ),
            (
                "Count",
                "Code",
                ["11", "00", "011", "101", "0100", "AB"],
                true,
                false,
            ),
        ] {
            let mut rows = vec![TableRow {
                cells: vec![cell(context, true, None), cell(label, true, None)],
            }];
            for (i, code) in values.iter().enumerate() {
                let align = (i == 1).then_some(TextAlignment::Center);
                rows.push(TableRow {
                    cells: vec![cell("7", false, None), cell(code, false, align)],
                });
            }
            let table = TableBlock {
                rows,
                visualization: None,
                before: vec![],
                after: vec![],
                source: None,
            };
            let mut style = ReaderStyle::default();
            if unified {
                style.typesetting = ReaderTypesetting::unified();
            }
            let layout = engine.shape_table(&source, &table, &style, 300.0).unwrap();
            let fraction = |i: usize| {
                let text = &layout.cells[i].text;
                let line = text.layout.get(text.lines.start).unwrap().metrics();
                line.offset / (text.available_width - line.advance + line.hanging_advance)
            };
            assert!(
                (fraction(3) - if right { 1.0 } else { 0.5 }).abs() < 0.02,
                "{context} {label} {values:?} unified={unified} offset={}",
                fraction(3)
            );
            assert!((fraction(5) - 0.5).abs() < 0.02, "explicit center");
        }
    }

    #[test]
    fn table_aligns_data_and_wrapped_text_columns_without_repositioning_headers() {
        use rebook_publication::BlockStyle;
        let cell = |value: &str, header, align| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun { text: value.into(), style: Default::default(), link: None })],
                style: BlockStyle::default(),
                source: None,
            },
            authored_alignment: align,
            column_span: 1,
            row_span: 1,
            header,
        };
        let mut locked_heading = cell("Status", false, None);
        locked_heading.text.style.keep_table_alignment = true;
        let rows = [
            vec![cell("Label", true, None), cell("Value", true, None), locked_heading],
            vec![cell("Group A", true, None), cell("−12.5%", false, None),
                cell("A long description of the group that will wrap into several lines in this narrow text column.", false, None)],
            vec![cell("Group B", false, None), cell("4,200", false, None), cell("Stable", false, None)],
            vec![cell("West", false, None), cell("8", false, Some(TextAlignment::Start)), cell("Active", false, None)],
        ];
        let table = TableBlock {
            visualization: None, before: vec![], after: vec![], source: None,
            rows: rows.into_iter().map(|cells| TableRow { cells }).collect(),
        };
        let source = EmptySource::new("table-column-alignments");
        for typesetting in [ReaderTypesetting::default(), ReaderTypesetting::unified()] {
            let style = ReaderStyle { typesetting, ..Default::default() };
            let layout = LayoutEngine::new().shape_table(&source, &table, &style, 330.0).unwrap();
            let fractions = |index: usize| {
                let text = &layout.cells[index].text;
                let line = text.layout.get(text.lines.start).unwrap().metrics();
                let free = text.available_width - line.advance + line.hanging_advance;
                assert!(free > 1.0, "{index}: {free}");
                line.offset / free
            };
            for i in [0, 1, 2, 3] {
                assert!((fractions(i) - 0.5).abs() < 0.02, "header {i}");
            }
            for i in [4, 7] {
                assert!((fractions(i) - 1.0).abs() < 0.02, "number {i}");
            }
            if style.typesetting == ReaderTypesetting::unified() {
                assert!((fractions(10) - 1.0).abs() < 0.02, "unified numeric cell 10");
            } else {
                assert!(fractions(10).abs() < 0.02, "authored left aligned cell 10");
            }
            assert!(layout.cells[5].text.lines.len() > 1);
            for i in [6, 8, 9, 11] {
                assert!(fractions(i).abs() < 0.02, "left aligned cell {i}");
            }
        }
    }

    #[test]
    fn unified_table_keeps_short_cells_on_one_line_when_space_allows() {
        let cell = |text: &str| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            },
            authored_alignment: None,
            column_span: 1,
            row_span: 1,
            header: false,
        };
        let table = TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            rows: vec![
                TableRow {
                    cells: vec![cell(""), cell("U.S."), cell("Norway")],
                },
                TableRow {
                    cells: vec![
                        cell("Introductory course"),
                        cell("1.7 books"),
                        cell("2.8 books"),
                    ],
                },
                TableRow {
                    cells: vec![
                        cell("Advanced course"),
                        cell("2.3 books"),
                        cell("2.8 books"),
                    ],
                },
            ],
            source: None,
        };
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        style.typography.font_size = 16.0;
        style.typesetting.table_font_scale = 0.8;

        let table = LayoutEngine::new()
            .shape_table(
                &EmptySource::new("table-short-cells"),
                &table,
                &style,
                744.0,
            )
            .unwrap();
        assert!(table.column_widths.iter().sum::<f32>() < 744.0);
        assert!(
            table.cells.iter().all(|cell| {
                if cell.text.text.is_empty() {
                    cell.text.lines.is_empty()
                } else {
                    cell.text.layout.len() == 1
                }
            }),
            "short table cells should remain unwrapped"
        );
    }

    #[test]
    fn table_label_column_reserves_word_width_and_padding() {
        let cell = |text: &str, header| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            },
            authored_alignment: Some(TextAlignment::Start),
            column_span: 1,
            row_span: 1,
            header,
        };
        let table = TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            source: None,
            rows: vec![
                TableRow {
                    cells: vec![
                        cell("Variable", true),
                        cell("Advantage", true),
                        cell("Disadvantage", true),
                    ],
                },
                TableRow {
                    cells: vec![
                        cell("Random", false),
                        cell(
                            "Improves external validity by using typical situations and people",
                            false,
                        ),
                        cell(
                            "Compromises internal validity by introducing additional variability in the measured behaviors",
                            false,
                        ),
                    ],
                },
                TableRow {
                    cells: vec![
                        cell("Control", false),
                        cell(
                            "Improves internal validity since differences in measured behaviors are more likely due to the test conditions",
                            false,
                        ),
                        cell(
                            "Compromises external validity by limiting responses to a specific circumstance or type of person",
                            false,
                        ),
                    ],
                },
            ],
        };
        let mut engine = LayoutEngine::new();
        for size in [16.0, 24.0, 32.0] {
            let mut style = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            };
            style.typography.font_size = size;
            for width in [size * 30.0, size * 42.0] {
                let prepared = engine
                    .shape_table(
                        &EmptySource::new("table-label-width"),
                        &table,
                        &style,
                        width,
                    )
                    .unwrap();
                assert!(prepared.column_widths.iter().sum::<f32>() <= width + 0.1);
                for cell in &prepared.cells {
                    let usable = prepared.column_widths[cell.column] - prepared.cell_padding * 2.0;
                    assert!(
                        cell.text.layout.width() <= usable + 0.1,
                        "column {} paints {} into {} at size {size}, width {width}",
                        cell.column,
                        cell.text.layout.width(),
                        usable
                    );
                    if cell.column == 0 {
                        assert_eq!(cell.text.layout.len(), 1);
                    }
                }
            }
        }
    }

    #[test]
    fn unified_typesetting_clears_authored_and_link_underlines() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "Linked and underlined".into(),
                style: TextStyle {
                    underline: true,
                    ..TextStyle::default()
                },
                link: Some(PublicationUrl::parse("chapter.xhtml#target").unwrap()),
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        let Inline::Text(run) = &resolved.content[0] else {
            panic!("expected text run");
        };
        assert!(!run.style.underline);
        assert!(run.link.is_some());
    }

    #[test]
    fn unified_font_sizes_replace_authored_scales_while_book_mode_preserves_them() {
        for kind in [
            TextBlockKind::Paragraph,
            TextBlockKind::Blockquote,
            TextBlockKind::QuoteAttribution,
        ] {
            let block = TextBlock {
                kind,
                content: [0.6, 0.75, 8.0 / 9.0, 1.0, 1.2, 1.5, 2.0, 3.0]
                    .into_iter()
                    .map(|size_scale| {
                        Inline::Text(TextRun {
                            text: "Mixed authored sizes".into(),
                            style: TextStyle {
                                size_scale,
                                ..TextStyle::default()
                            },
                            link: None,
                        })
                    })
                    .collect(),
                style: rebook_publication::BlockStyle::default(),
                source: None,
            };
            let book = ReaderStyle::default();
            assert_eq!(
                resolve_text_block(&block, &book, TextContext::Flow).content,
                block.content
            );
            let unified = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..book
            };
            let resolved = resolve_text_block(&block, &unified, TextContext::Flow);
            let expected = match kind {
                TextBlockKind::Blockquote => 0.95,
                TextBlockKind::QuoteAttribution => 0.88,
                _ => 1.0,
            };
            for inline in &resolved.content {
                let Inline::Text(run) = inline else {
                    panic!("expected text")
                };
                assert!((run.style.size_scale - expected).abs() < 0.0001);
            }
        }
    }

    #[test]
    fn unified_block_sizes_override_authored_keywords_and_preserve_local_sizes() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for kind in [
            TextBlockKind::Paragraph,
            TextBlockKind::Heading(2),
            TextBlockKind::Caption,
            TextBlockKind::Blockquote,
            TextBlockKind::QuoteAttribution,
            TextBlockKind::Preformatted,
            TextBlockKind::FootnoteDefinition,
            TextBlockKind::DefinitionTerm { depth: 0 },
            TextBlockKind::DefinitionDescription { depth: 0 },
            TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            },
            TextBlockKind::HeadingOrdinal(2),
        ] {
            for size in [0.6, 0.75, 8.0 / 9.0, 1.0, 1.2, 1.5, 2.0, 3.0, 1.25] {
                let block = TextBlock {
                    kind,
                    source: None,
                    style: Default::default(),
                    content: vec![Inline::Text(TextRun {
                        text: "Sized text 大小字".into(),
                        link: None,
                        style: TextStyle {
                            size_scale: size,
                            keyword_size_scale: Some(size),
                            ..Default::default()
                        },
                    })],
                };
                for context in [TextContext::Flow, TextContext::Table] {
                    let resolved = resolve_text_block(&block, &style, context);
                    let Inline::Text(run) = &resolved.content[0] else {
                        panic!("text");
                    };
                    let expected = if context == TextContext::Table {
                        style.typesetting.table_font_scale
                    } else {
                        match kind {
                            TextBlockKind::Heading(2) | TextBlockKind::HeadingOrdinal(2) => {
                                unified_heading_scale(style.typesetting.heading_scale, 2)
                            }
                            TextBlockKind::Caption => style.typesetting.caption_font_scale,
                            TextBlockKind::Blockquote => 0.95,
                            TextBlockKind::QuoteAttribution => 0.88,
                            TextBlockKind::Preformatted => 0.9,
                            _ => 1.0,
                        }
                    };
                    assert_eq!(run.style.size_scale, expected);
                }
                assert_eq!(
                    resolve_text_block(&block, &ReaderStyle::default(), TextContext::Flow).content,
                    block.content
                );
            }
        }
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            source: None,
            style: Default::default(),
            content: [
                TextBaseline::Normal,
                TextBaseline::Superscript,
                TextBaseline::Subscript,
            ]
            .into_iter()
            .map(|baseline| {
                Inline::Text(TextRun {
                    text: "text".into(),
                    link: None,
                    style: TextStyle {
                        baseline,
                        size_scale: 0.4,
                        keyword_size_scale: Some(0.75),
                        inline_size_scale: Some(0.75),
                        ..Default::default()
                    },
                })
            })
            .collect(),
        };
        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        for (inline, expected) in resolved.content.iter().zip([0.75, 0.75 * 0.7, 0.75 * 0.75]) {
            let Inline::Text(run) = inline else {
                panic!("text");
            };
            assert_eq!(run.style.size_scale, expected);
        }
    }

    #[test]
    fn unified_quotes_clear_authored_bold_and_italic_styles() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        for kind in [TextBlockKind::Blockquote, TextBlockKind::QuoteAttribution] {
            let block = TextBlock {
                kind,
                content: (0..4)
                    .map(|source| {
                        Inline::Text(TextRun {
                            text: "Authored emphasis 与翻译后的强调".into(),
                            style: TextStyle {
                                bold: true,
                                italic: true,
                                emphasis: source == 1,
                                alternate_voice: source == 2,
                                citation: source == 3,
                                ..TextStyle::default()
                            },
                            link: None,
                        })
                    })
                    .collect(),
                style: rebook_publication::BlockStyle::default(),
                source: None,
            };

            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            for inline in &resolved.content {
                let Inline::Text(run) = inline else {
                    panic!("expected text run");
                };
                assert!(!run.style.bold);
                assert!(!run.style.italic);
            }
            let book_style = ReaderStyle::default();
            let original = resolve_text_block(&block, &book_style, TextContext::Flow);
            assert_eq!(original.content, block.content);
        }
    }

    #[test]
    fn unified_quotes_justify_baseline_alignment_and_preserve_special_alignment() {
        let block = TextBlock {
            kind: TextBlockKind::Blockquote,
            content: vec![Inline::Text(TextRun {
                text: "An indented quotation with baseline alignment".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                margin_start: 60.0,
                indent: 32.0,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle {
            typography: ReaderTypography {
                font_size: 20.0,
                ..ReaderTypography::default()
            },
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert_eq!(resolved.style.align, TextAlignment::Justify);
        assert!((resolved.style.indent - 40.0).abs() < 0.001);
        assert!(resolved.style.margin_start.abs() < 0.001);
        let (start_offset, _, first_line_indent) = resolve_text_measure(&resolved, 320.0, 40.0);
        assert!(start_offset.abs() < 0.001);
        assert!((first_line_indent - 40.0).abs() < 0.001);

        let mut authored_start = block.clone();
        authored_start.style.authored_alignment = Some(TextAlignment::Start);
        let resolved = resolve_text_block(&authored_start, &style, TextContext::Flow);
        assert_eq!(resolved.style.align, TextAlignment::Justify);

        for alignment in [
            TextAlignment::Center,
            TextAlignment::End,
            TextAlignment::Justify,
        ] {
            let mut specially_aligned = block.clone();
            specially_aligned.style.align = alignment;
            specially_aligned.style.authored_alignment = Some(alignment);
            let resolved = resolve_text_block(&specially_aligned, &style, TextContext::Flow);
            assert_eq!(resolved.style.align, alignment);
        }

        let mut unindented = block;
        unindented.style.indent = 0.0;
        let resolved = resolve_text_block(&unindented, &style, TextContext::Flow);
        assert_eq!(resolved.style.align, TextAlignment::Justify);
        assert!(resolved.style.indent.abs() < 0.001);
    }

    #[test]
    fn unified_typesetting_applies_a_consistent_list_indent() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            },
            content: vec![Inline::Text(TextRun {
                text: "A list item".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                margin_start: 90.0,
                margin_start_fraction: 0.2,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((resolved.style.margin_start - 40.0).abs() < 0.001);
        assert!(resolved.style.margin_start_fraction.abs() < 0.001);
    }

    #[test]
    fn translated_lists_follow_their_display_paragraph_indent_and_share_the_level_step() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        for depth in 0..3 {
            let block = |display| TextBlock {
                kind: TextBlockKind::ListItem {
                    ordered: false,
                    ordinal: 1,
                    depth,
                    marker_visible: true,
                },
                content: vec![Inline::Text(TextRun {
                    text: "A list item".into(),
                    style: TextStyle {
                        display_writing_system: Some(display),
                        ..Default::default()
                    },
                    link: None,
                })],
                style: Default::default(),
                source: None,
            };
            let latin = block(WritingSystem::Latin);
            let cjk = block(WritingSystem::Cjk);
            let original = resolve_text_block(&latin, &style, TextContext::Flow);
            let translated = resolve_text_block(&cjk, &style, TextContext::Flow);
            assert_eq!(original.style.margin_start, style.typography.font_size * (1.5 + f32::from(depth) * style.typesetting.list_indent_em));
            assert_eq!(translated.style.margin_start, style.typography.font_size * (2.0 + f32::from(depth) * style.typesetting.list_indent_em));
            assert_eq!(original.style.indent, translated.style.indent);
        }
        let paragraph = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "中文正文".into(),
                style: TextStyle {
                    display_writing_system: Some(WritingSystem::Cjk),
                    ..Default::default()
                },
                link: None,
            })],
            style: Default::default(),
            source: None,
        };
        assert_eq!(
            resolve_text_block(&paragraph, &style, TextContext::Flow)
                .style
                .indent,
            style.typography.font_size * 2.0
        );
    }

    #[test]
    fn table_optimizer_reuses_widths_but_remeasures_translated_cell_text() {
        let cell = |text: &str| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: Default::default(),
                    link: None,
                })],
                style: Default::default(),
                source: None,
            },
            row_span: 1,
            column_span: 1,
            header: false,
            authored_alignment: None,
        };
        let mut table = TableBlock {
            visualization: None,
            source: None,
            before: vec![],
            after: vec![],
            rows: vec![
                TableRow {
                    cells: vec![
                        cell("Label"),
                        cell(
                            "A description with many short words, which must wrap in a narrow table.",
                        ),
                    ],
                },
                TableRow {
                    cells: vec![
                        cell("Second label"),
                        cell(
                            "Another description with a different number of words and a longer explanation.",
                        ),
                    ],
                },
            ],
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        let mut engine = LayoutEngine::new();
        let source = EmptySource::new("table-language");
        let original = engine.shape_table(&source, &table, &style, 480.).unwrap();
        assert!(original.column_widths.iter().sum::<f32>() <= 480.01);
        let repeat = engine.shape_table(&source, &table, &style, 480.).unwrap();
        assert_eq!(original.column_widths, repeat.column_widths);
        table.rows[0].cells[0] = cell("翻译后的这一列现在包含很长的中文说明，需要重新分配宽度");
        let translated = engine.shape_table(&source, &table, &style, 480.).unwrap();
        assert_ne!(original.column_widths, translated.column_widths);
        assert!(translated.column_widths.iter().sum::<f32>() <= 480.01);
    }

    #[test]
    fn unified_typesetting_increases_indent_for_nested_list_items() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 2,
                marker_visible: true,
            },
            content: vec![Inline::Text(TextRun {
                text: "A nested list item".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((resolved.style.margin_start - 100.0).abs() < 0.001);
        assert!(resolved.style.margin_start_fraction.abs() < 0.001);
    }

    #[test]
    fn unified_typesetting_normalizes_markerless_nested_list_items() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 1,
                marker_visible: false,
            },
            content: vec![Inline::Text(TextRun {
                text: "A marker-less nested outline item".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle {
                margin_start: 75.2,
                margin_start_fraction: 0.0,
                indent: -17.6,
                ..rebook_publication::BlockStyle::default()
            },
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((resolved.style.margin_start - 70.0).abs() < 0.001);
        assert!(resolved.style.margin_start_fraction.abs() < 0.001);
        assert!(resolved.style.indent.abs() < 0.001);
        assert!(list_marker_prefix(resolved.kind).is_empty());
    }

    #[test]
    fn unified_typesetting_distinguishes_definition_terms_and_descriptions() {
        let text = || {
            vec![Inline::Text(TextRun {
                text: "Definition".into(),
                style: TextStyle::default(),
                link: None,
            })]
        };
        let term = TextBlock {
            kind: TextBlockKind::DefinitionTerm { depth: 0 },
            content: text(),
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let description = TextBlock {
            kind: TextBlockKind::DefinitionDescription { depth: 0 },
            content: text(),
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let resolved_term = resolve_text_block(&term, &style, TextContext::Flow);
        let resolved_description = resolve_text_block(&description, &style, TextContext::Flow);
        assert!(resolved_term.style.margin_start.abs() < 0.001);
        assert!((resolved_description.style.margin_start - 30.0).abs() < 0.001);
        let Inline::Text(term_text) = &resolved_term.content[0] else {
            panic!("expected definition term text");
        };
        assert!(term_text.style.bold);
    }

    #[test]
    fn unified_typesetting_applies_first_line_paragraph_indent() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "A sufficiently long paragraph that wraps onto another line so its first-line indentation can be distinguished from continuation lines.".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let resolved = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((resolved.style.indent - 40.0).abs() < 0.001);

        let mut engine = LayoutEngine::new();
        let prepared = engine.shape_text_with_min_width(&resolved, &style, 320.0, 40.0);
        assert!(prepared.layout.len() > 1);
        let first_offset = prepared.layout.get(0).unwrap().metrics().offset;
        let continuation_offset = prepared.layout.get(1).unwrap().metrics().offset;
        assert!((first_offset - 40.0).abs() < 0.01);
        assert!(continuation_offset.abs() < 0.01);
    }

    #[test]
    fn automatic_paragraph_indent_uses_publication_writing_system() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "Paragraph".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            writing_system: WritingSystem::Cjk,
            ..ReaderStyle::default()
        };

        let cjk = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((cjk.style.indent - 40.0).abs() < 0.001);

        style.writing_system = WritingSystem::Latin;
        let latin = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((latin.style.indent - 30.0).abs() < 0.001);

        style.typesetting.paragraph_indent_mode = ParagraphIndentMode::Custom;
        style.typesetting.paragraph_indent_em = 0.8;
        let custom = resolve_text_block(&block, &style, TextContext::Flow);
        assert!((custom.style.indent - 16.0).abs() < 0.001);
    }

    #[test]
    fn reader_typography_uses_downloadable_defaults_and_safe_system_fallbacks() {
        let typography = ReaderTypography::default();
        assert_eq!(typography.default_font, ReaderDefaultFont::Serif);
        assert_eq!(typography.default_cjk_font, "LXGW WenKai GB Screen");
        assert_eq!(typography.serif_font, "Literata");
        assert_eq!(typography.sans_serif_font, "Arial");
        assert!(typography.other_font.is_empty());
        assert_eq!(
            typography.cjk_default_font,
            Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "Literata".into(),
            })
        );
        assert!(typography.latin_cjk_font.is_none());
        assert_eq!(typography.monospace_font, default_monospace_font());
        assert!((typography.font_size - 20.0).abs() < f32::EPSILON);
        assert!((typography.minimum_font_size - 12.0).abs() < f32::EPSILON);
        assert_eq!(typography.font_weight, 400);
        assert!(typography.serif_stack().starts_with("\"Literata\""));
        assert!(typography.serif_stack().contains("\"Microsoft YaHei\""));
        assert!(typography.serif_stack().contains("\"PingFang SC\""));
        assert!(!typography.serif_stack().contains("\"SimSun\""));
        assert!(typography.serif_stack().ends_with("serif"));
        assert!(
            typography
                .sans_serif_stack()
                .contains("\"Microsoft YaHei\"")
        );
        assert!(typography.sans_serif_stack().ends_with("sans-serif"));
        assert_eq!(
            typography.monospace_stack(),
            format!(
                "\"{}\", \"LXGW WenKai GB Screen\", monospace",
                default_monospace_font()
            )
        );
        assert!(!typography.monospace_stack().contains("Fira Code"));
    }

    #[test]
    fn selected_cjk_fonts_replace_wenkai_in_every_stack() {
        let typography = ReaderTypography {
            default_cjk_font: "CJK Primary".into(),
            latin_cjk_font: Some("CJK for Latin".into()),
            ..Default::default()
        };
        assert_eq!(
            typography.selected_families(WritingSystem::Cjk),
            ["CJK Primary", "Literata", default_monospace_font()],
        );
        assert_eq!(
            typography.selected_families(WritingSystem::Latin),
            ["CJK for Latin", "Literata", default_monospace_font()],
        );
        for stack in [
            typography.default_stack_for(WritingSystem::Cjk),
            typography.default_stack_for(WritingSystem::Latin),
            typography.serif_stack(),
            typography.sans_serif_stack(),
            typography.monospace_stack(),
            typography.monospace_stack_for(WritingSystem::Latin),
        ] {
            assert!(!stack.contains("LXGW"), "{stack}");
        }
    }

    #[test]
    fn typography_selects_independent_cjk_and_latin_book_stacks() {
        let typography = ReaderTypography {
            default_font: ReaderDefaultFont::Serif,
            default_cjk_font: "CJK Primary".into(),
            serif_font: "Latin Primary".into(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::SansSerif,
                family: "CJK Western".into(),
            }),
            latin_cjk_font: Some("Latin CJK Fallback".into()),
            ..ReaderTypography::default()
        };

        assert!(
            typography
                .default_stack_for(WritingSystem::Cjk)
                .starts_with("\"CJK Primary\", \"CJK Western\"")
        );
        assert!(
            typography
                .cjk_western_override_stack()
                .starts_with("\"CJK Western\", \"CJK Primary\"")
        );
        assert!(
            typography
                .default_stack_for(WritingSystem::Latin)
                .starts_with("\"Latin Primary\", \"Latin CJK Fallback\"")
        );
        assert_eq!(
            typography.default_stack_for(WritingSystem::Unknown),
            typography.default_stack_for(WritingSystem::Latin)
        );
    }

    #[test]
    fn western_font_ranges_isolate_latin_digits_currency_and_math_from_cjk() {
        assert!(western_font_ranges("今天天气真好，“我们去散步吧”——好！").is_empty());
        let text = "第 2026 年，New York 的价格是 €12.50 ± 5%。";
        let slices: Vec<&str> = western_font_ranges(text)
            .into_iter()
            .map(|r| &text[r])
            .collect();
        assert_eq!(slices, vec!["2026", "New York", "€12.50 ± 5%"]);
    }

    #[test]
    fn other_font_category_uses_the_selected_family_with_a_safe_fallback() {
        let typography = ReaderTypography {
            default_font: ReaderDefaultFont::Other,
            other_font: "Decorative Reader".into(),
            ..ReaderTypography::default()
        };

        let stack = typography.default_stack_for(WritingSystem::Latin);
        assert!(stack.starts_with("\"Decorative Reader\""));
        assert!(stack.ends_with("sans-serif"));
    }

    #[test]
    fn legacy_ysabeau_defaults_migrate_to_literata() {
        let mut typography = ReaderTypography {
            default_font: ReaderDefaultFont::Other,
            serif_font: "Georgia".into(),
            other_font: " Ysabeau Office ".into(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Other,
                family: "Ysabeau Office".into(),
            }),
            ..ReaderTypography::default()
        };

        typography.normalize();

        assert_eq!(typography.default_font, ReaderDefaultFont::Serif);
        assert_eq!(typography.serif_font, "Literata");
        assert!(typography.other_font.is_empty());
        assert_eq!(
            typography.cjk_default_font,
            Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "Literata".into(),
            })
        );
    }

    #[test]
    fn transitional_literata_other_category_is_canonicalized_as_serif() {
        let mut typography = ReaderTypography {
            default_font: ReaderDefaultFont::Other,
            serif_font: "Georgia".into(),
            other_font: "Literata".into(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Other,
                family: "Literata".into(),
            }),
            ..ReaderTypography::default()
        };

        typography.normalize();

        assert_eq!(typography.default_font, ReaderDefaultFont::Serif);
        assert_eq!(typography.serif_font, "Literata");
        assert!(typography.other_font.is_empty());
        assert_eq!(
            typography.cjk_default_font,
            Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "Literata".into(),
            })
        );
    }

    #[test]
    fn optical_size_tracks_each_span_size_in_typographic_points() {
        assert!((optical_size_for_font(4.0) - 7.0).abs() < f32::EPSILON);
        assert!((optical_size_for_font(20.0) - 15.0).abs() < f32::EPSILON);
        assert!((optical_size_for_font(32.0) - 24.0).abs() < f32::EPSILON);
        assert!((optical_size_for_font(120.0) - 72.0).abs() < f32::EPSILON);
    }

    #[test]
    fn cjk_prose_digits_use_the_configured_western_font() {
        const LITERATA: &[u8] = include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf");
        const CJK: &[u8] = include_bytes!("../../../assets/fonts/LXGWWenKaiGBScreen.ttf");
        let literata = ReaderFontBlob::new(Arc::new(LITERATA));
        let cjk = ReaderFontBlob::new(Arc::new(CJK));
        let mut engine = LayoutEngine::with_fonts([literata, cjk]);
        let text = "卷二，93页14行—94页1—4行";
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typography: ReaderTypography {
                default_font: ReaderDefaultFont::Other,
                other_font: "Literata".into(),
                cjk_default_font: Some(ReaderFontChoice {
                    category: ReaderDefaultFont::Other,
                    family: "Literata".into(),
                }),
                ..ReaderTypography::default()
            },
            writing_system: WritingSystem::Cjk,
            ..ReaderStyle::default()
        };
        let prepared = engine.shape_text_with_min_width(&block, &style, 800.0, 40.0);
        let runs = prepared
            .layout
            .lines()
            .flat_map(|line| line.items())
            .filter_map(|item| match item {
                PositionedLayoutItem::GlyphRun(glyphs) => Some((
                    text[glyphs.run().text_range()].to_owned(),
                    glyphs.run().font().data.as_ref() == LITERATA,
                )),
                PositionedLayoutItem::InlineBox(_) => None,
            })
            .collect::<Vec<_>>();

        assert!(
            runs.iter()
                .filter(|(run, _)| run.chars().any(|character| character.is_ascii_digit()))
                .all(|(_, uses_literata)| *uses_literata),
            "CJK prose digits did not use Literata: {runs:?}"
        );
    }

    #[test]
    fn literata_defaults_to_lining_figures() {
        use parley::FontFeatures;

        const LITERATA: &[u8] = include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf");
        const LITERATA_ITALIC: &[u8] =
            include_bytes!("../../../assets/fonts/Literata-Italic-opsz-wght.ttf");
        let literata = ReaderFontBlob::new(Arc::new(LITERATA));
        let literata_italic = ReaderFontBlob::new(Arc::new(LITERATA_ITALIC));
        let mut engine = LayoutEngine::with_fonts([literata, literata_italic]);
        let mut glyph_ids = |features: Option<&str>, italic: bool| {
            let mut builder = engine.layout_context.ranged_builder(
                &mut engine.font_context,
                "0123456789",
                1.0,
                false,
            );
            builder.push_default(StyleProperty::FontFamily(FontFamily::from("Literata")));
            builder.push_default(StyleProperty::FontSize(20.0));
            if italic {
                builder.push_default(StyleProperty::FontStyle(FontStyle::Italic));
            }
            if let Some(features) = features {
                builder.push_default(StyleProperty::FontFeatures(FontFeatures::from(features)));
            }
            let mut layout: Layout<TextBrush> = builder.build("0123456789").into();
            layout.break_all_lines(None);
            layout
                .get(0)
                .unwrap()
                .items()
                .flat_map(|item| match item {
                    PositionedLayoutItem::GlyphRun(run) => {
                        run.glyphs().map(|glyph| glyph.id).collect::<Vec<_>>()
                    }
                    PositionedLayoutItem::InlineBox(_) => Vec::new(),
                })
                .collect::<Vec<_>>()
        };

        for italic in [false, true] {
            let default = glyph_ids(None, italic);
            let lining = glyph_ids(Some("\"lnum\""), italic);
            let oldstyle = glyph_ids(Some("\"onum\""), italic);
            assert_eq!(default, lining);
            assert_ne!(default, oldstyle);
        }
    }

    #[test]
    fn reader_typography_normalizes_persisted_values() {
        let mut typography = ReaderTypography {
            default_cjk_font: "  ".into(),
            serif_font: "  Georgia  ".into(),
            sans_serif_font: String::new(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "  ".into(),
            }),
            latin_cjk_font: Some("  ".into()),
            monospace_font: String::new(),
            font_size: f32::NAN,
            minimum_font_size: -4.0,
            font_weight: 455,
            ..ReaderTypography::default()
        };
        typography.normalize();
        assert_eq!(typography.default_cjk_font, "LXGW WenKai GB Screen");
        assert_eq!(typography.serif_font, "Georgia");
        assert_eq!(typography.sans_serif_font, "Arial");
        assert!(typography.cjk_default_font.is_none());
        assert!(typography.latin_cjk_font.is_none());
        assert_eq!(typography.monospace_font, default_monospace_font());
        assert!((typography.font_size - 20.0).abs() < f32::EPSILON);
        assert!((typography.minimum_font_size - 1.0).abs() < f32::EPSILON);
        assert_eq!(typography.font_weight, 455);

        typography.default_cjk_font = "LXGW WenKai".into();
        typography.normalize();
        assert_eq!(typography.default_cjk_font, "LXGW WenKai GB Screen");
    }

    #[test]
    fn unavailable_cjk_preference_is_repaired_to_a_validated_family() {
        let families = ReaderFontFamilies {
            all: vec![
                "LXGW WenKai GB Screen".into(),
                "Georgia".into(),
                "Arial".into(),
                "Consolas".into(),
            ],
            chinese: vec!["LXGW WenKai GB Screen".into()],
            serif: vec!["Georgia".into()],
            sans_serif: vec!["Arial".into()],
            monospace: vec!["Consolas".into()],
            ..ReaderFontFamilies::default()
        };
        let mut typography = ReaderTypography {
            default_font: ReaderDefaultFont::Other,
            default_cjk_font: "宋体".into(),
            serif_font: "Unavailable Serif".into(),
            sans_serif_font: "Unavailable Sans".into(),
            other_font: "Unavailable Other".into(),
            cjk_default_font: Some(ReaderFontChoice {
                category: ReaderDefaultFont::Serif,
                family: "Unavailable CJK Western".into(),
            }),
            latin_cjk_font: Some("Unavailable CJK".into()),
            monospace_font: "Unavailable Mono".into(),
            ..ReaderTypography::default()
        };

        assert!(families.repair_typography(&mut typography));
        assert_eq!(typography.default_cjk_font, "LXGW WenKai GB Screen");
        assert_eq!(typography.serif_font, "Georgia");
        assert_eq!(typography.sans_serif_font, "Arial");
        assert_eq!(typography.default_font, ReaderDefaultFont::Serif);
        assert!(typography.other_font.is_empty());
        assert!(typography.cjk_default_font.is_none());
        assert!(typography.latin_cjk_font.is_none());
        assert_eq!(typography.monospace_font, "Consolas");
        assert!(!families.repair_typography(&mut typography));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the Windows SimSun and NSimSun fonts"]
    fn simsun_outlines_are_selectable_and_survive_settings_repair() {
        let mut engine = LayoutEngine::new();
        for prefer_cjk in [false, true] {
            let families = engine.available_reader_font_families_with_locale(prefer_cjk);
            for names in [["SimSun", "宋体"], ["NSimSun", "新宋体"]] {
                let family = families
                    .chinese
                    .iter()
                    .find(|name| names.contains(&name.as_str()))
                    .unwrap_or_else(|| panic!("missing {names:?} in Chinese reader fonts"));
                let mut typography = ReaderTypography {
                    default_cjk_font: family.clone(),
                    ..ReaderTypography::default()
                };
                families.repair_typography(&mut typography);
                assert_eq!(&typography.default_cjk_font, family);
            }
        }
    }

    #[test]
    fn reader_font_classification_uses_panose_and_fixed_pitch_metadata() {
        let serif = classify_reader_font(Some(&[2, 2, 5, 3, 0, 0, 0, 0, 0, 0]), None, false);
        assert!(serif.serif);
        assert!(!serif.sans_serif);
        assert!(!serif.monospace);

        let sans = classify_reader_font(Some(&[2, 11, 5, 3, 0, 0, 0, 0, 0, 0]), None, false);
        assert!(!sans.serif);
        assert!(sans.sans_serif);
        assert!(!sans.monospace);

        let monospace = classify_reader_font(Some(&[2, 11, 5, 9, 0, 0, 0, 0, 0, 0]), None, false);
        assert!(!monospace.serif);
        assert!(!monospace.sans_serif);
        assert!(monospace.monospace);

        assert!(classify_reader_font(None, None, true).monospace);

        let family_class_serif = classify_reader_font(Some(&[0; 10]), Some(1 << 8), false);
        assert!(family_class_serif.serif);
        let family_class_sans = classify_reader_font(Some(&[0; 10]), Some(8 << 8), false);
        assert!(family_class_sans.sans_serif);
        let unclassified = classify_reader_font(Some(&[0; 10]), Some(10 << 8), false);
        assert!(!unclassified.serif && !unclassified.sans_serif && !unclassified.monospace);

        assert!(infer_reader_font_classification("Sitka Text").serif);
        assert!(infer_reader_font_classification("Segoe UI Variable Text").sans_serif);
        assert!(infer_reader_font_classification("Comic Sans MS").sans_serif);
        assert!(infer_reader_font_classification("Literata").serif);
        assert!(is_symbolic_reader_font("Symbol", Some(&[5; 10]), None));
        assert!(is_symbolic_reader_font("DejaVu Math TeX Gyre", None, None));
    }

    #[test]
    fn default_page_geometry_compacts_only_the_top_inset() {
        let style = ReaderStyle::default();
        let geometry = resolve_page_geometry(800.0, 600.0, &style);

        assert!((style.top_margin - DEFAULT_TOP_MARGIN).abs() < f32::EPSILON);
        assert!((style.bottom_margin - DEFAULT_BOTTOM_MARGIN).abs() < f32::EPSILON);
        assert!((geometry.top - DEFAULT_TOP_MARGIN).abs() < f32::EPSILON);
        assert!((geometry.bottom - (600.0 - DEFAULT_BOTTOM_MARGIN)).abs() < f32::EPSILON);
    }

    #[test]
    fn wide_viewports_cap_and_center_each_reading_column() {
        let viewport_width = 3_000.0;
        let page_height = 900.0;
        let single = resolve_page_geometry(
            viewport_width,
            page_height,
            &ReaderStyle {
                spread: SpreadMode::Single,
                ..ReaderStyle::default()
            },
        );
        assert_eq!(single.visible_pages, 1);
        assert!((single.width - MAX_COLUMN_WIDTH).abs() < f32::EPSILON);
        assert!((single.left - (viewport_width - MAX_COLUMN_WIDTH) / 2.0).abs() < f32::EPSILON);

        let scroll = resolve_page_geometry(
            viewport_width,
            page_height,
            &ReaderStyle {
                spread: SpreadMode::Scroll,
                ..ReaderStyle::default()
            },
        );
        assert_eq!(scroll.visible_pages, 1);
        assert!((scroll.width - single.width).abs() < f32::EPSILON);
        assert!((scroll.left - single.left).abs() < f32::EPSILON);
        assert!((scroll.top - single.top).abs() < f32::EPSILON);
        assert!((scroll.bottom - single.bottom).abs() < f32::EPSILON);

        let double = resolve_page_geometry(
            viewport_width,
            page_height,
            &ReaderStyle {
                spread: SpreadMode::Double,
                ..ReaderStyle::default()
            },
        );
        let spread_width = MAX_COLUMN_WIDTH * 2.0 + DEFAULT_COLUMN_GAP;
        assert_eq!(double.visible_pages, 2);
        assert!((double.width - MAX_COLUMN_WIDTH).abs() < f32::EPSILON);
        assert!((double.left - (viewport_width - spread_width) / 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn zero_column_gap_places_double_pages_next_to_each_other() {
        let geometry = resolve_page_geometry(
            1_200.0,
            700.0,
            &ReaderStyle {
                spread: SpreadMode::Double,
                column_gap: 0.0,
                ..ReaderStyle::default()
            },
        );

        assert_eq!(geometry.visible_pages, 2);
        assert!((geometry.continuation_offset_x - geometry.width).abs() < f32::EPSILON);
    }

    #[test]
    fn wrapped_list_items_use_the_full_marker_advance_as_hanging_indent() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            },
            content: vec![Inline::Text(TextRun {
                text: "Create hierarchy. Type embodies what you want to say with your design, and it creates and supports your website structure.".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let mut engine = LayoutEngine::new();
        let prepared =
            engine.shape_text_with_min_width(&block, &ReaderStyle::default(), 320.0, 40.0);
        assert!(prepared.layout.len() > 1);
        let marker_width = engine.measure_list_marker_width(
            "•\u{00a0}",
            &ReaderStyle::default().typography.default_stack(),
            &ReaderStyle::default().typography,
        );
        let continuation_x = prepared.layout.get(1).unwrap().metrics().offset;
        assert!((continuation_x - marker_width).abs() < 0.01);
    }

    #[test]
    fn optimized_list_text_stays_inside_the_shared_right_edge() {
        let block = TextBlock {
            kind: TextBlockKind::ListItem { ordered:true, ordinal:1, depth:0, marker_visible:true },
            content: vec![Inline::Text(TextRun {
                text: "In continuous signaling you often have to amplify the signal to compensate for natural losses along the way. Any error made at one stage is amplified by the next stage. ".repeat(5),
                style: TextStyle::default(), link:None,
            })],
            style: BlockStyle { align:TextAlignment::Justify, ..BlockStyle::default() }, source:None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let prepared = LayoutEngine::new().shape_text_with_min_width(&block, &style, 480.0, 40.0);
        assert!(prepared.layout.len() > 2);
        for line in prepared.layout.lines().take(prepared.layout.len() - 1) {
            let end = linebreak::parley::positioned_line_content_end(line);
            assert!(
                (end - prepared.available_width).abs() < 1.0,
                "list text right edge {end} differs from available width {}",
                prepared.available_width
            );
        }
    }

    #[test]
    fn unified_markers_keep_source_offsets_and_align_wrapped_body() {
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for (prefix, count, ordered, ordinal) in [
            ("● ", 2, false, 1), ("·", 1, false, 1), ("◆ ", 2, false, 1),
            ("12. ", 4, true, 12), ("A) ", 3, true, 1), ("①", 1, true, 1),
            ("一、", 2, true, 1), ("iv. ", 4, true, 4),
        ] {
            let block = TextBlock {
                kind: TextBlockKind::ListItem {
                    ordered,
                    ordinal,
                    depth: 0,
                    marker_visible: false,
                },
                content: vec![Inline::Text(TextRun {
                    text: format!(
                        "{prefix}Create hierarchy. Type embodies what you want to say with your design, and it creates and supports your website structure."
                    ),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle {
                    authored_list_marker: Some(count),
                    ..Default::default()
                },
                source: None,
            };
            let mut engine = LayoutEngine::new();
            let resolved = resolve_text_block(&block, &style, TextContext::Flow);
            let prepared = engine.shape_text_with_min_width(&resolved, &style, 260.0, 40.0);
            assert!(prepared.layout.len() > 1);
            let unified_prefix = if ordered { format!("{ordinal}.\u{00a0}") } else { "•\u{00a0}".into() };
            assert!(prepared.text.starts_with(&unified_prefix));
            assert_eq!(prepared.source_text_start, unified_prefix.len());
            assert_eq!(prepared.text[prepared.source_text_start..].chars().count(),
                block.content.iter().filter_map(|i| if let Inline::Text(r) = i { Some(r.text.chars().count()) } else { None }).sum::<usize>());
            let advance = engine.measure_list_marker_width(
                &unified_prefix,
                &style.typography.default_stack(),
                &style.typography,
            );
            assert!((prepared.layout.get(1).unwrap().metrics().offset - advance).abs() < 0.01);
            let book_mode =
                engine.shape_text_with_min_width(&block, &ReaderStyle::default(), 260.0, 40.0);
            assert!(book_mode.text.starts_with(prefix));
            assert!(
                book_mode.layout.get(1).unwrap().metrics().offset.abs() < 0.01,
                "prefix {prefix:?}, book offset {:?}",
                book_mode.layout.get(1).unwrap().metrics().offset
            );
        }
    }

    #[test]
    #[ignore = "Set TORTO_LAYOUT_TEST_TEXT to paragraphs extracted from a local PDF"]
    fn diagnose_local_pdf_english_hyphenation() {
        let input = std::fs::read_to_string(
            std::env::var_os("TORTO_LAYOUT_TEST_TEXT").expect("local paragraph fixture"),
        )
        .unwrap();
        let reader_style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let mut totals = [0; 3];
        for (index, text) in input.split("\n\n").enumerate() {
            let mut counts = [0; 3];
            for (case, explicit_english, languages) in [
                (0, false, vec![]),
                (1, false, vec!["en-US".into()]),
                (2, true, vec![]),
            ] {
                let block = TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(TextRun {
                        text: text.into(),
                        style: TextStyle {
                            language: if explicit_english {
                                rebook_publication::TextLanguage::English
                            } else {
                                rebook_publication::TextLanguage::Unspecified
                            },
                            ..TextStyle::default()
                        },
                        link: None,
                    })],
                    style: BlockStyle::default(),
                    source: None,
                };
                let mut engine = LayoutEngine::new();
                engine.publication_languages = languages;
                for width in (360_u16..=840).step_by(40) {
                    let prepared = engine.shape_text_with_min_width(
                        &block,
                        &reader_style,
                        f32::from(width),
                        40.0,
                    );
                    counts[case] += prepared.hyphens.len();
                    assert_eq!(
                        prepared.text.as_ref(),
                        text,
                        "display hyphens must not rewrite source text"
                    );
                }
            }
            assert_eq!(counts[0], 0);
            for case in 0..3 {
                totals[case] += counts[case];
            }
            eprintln!(
                "Paragraph {} selected hyphens across 13 widths: unspecified={}, book_en={}, inline_en={}",
                index + 1,
                counts[0],
                counts[1],
                counts[2]
            );
        }
        assert!(totals[1] > 0 && totals[2] > 0);
        eprintln!("Totals: {totals:?}");
    }

    #[test]
    fn optimized_english_paragraph_prepares_only_selected_line_hyphens() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "Extraordinary typographical considerations improve international readability and representation.".into(),
                style: TextStyle {
                    language: rebook_publication::TextLanguage::EnglishUs,
                    ..TextStyle::default()
                },
                link: None,
            })],
            style: BlockStyle {
                align: TextAlignment::Justify,
                ..BlockStyle::default()
            },
            source: None,
        };
        let mut engine = LayoutEngine::new();
        engine.publication_languages = vec!["en-US".into()];
        let reader_style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let prepared = (100_u16..=240)
            .step_by(5)
            .map(|width| {
                engine.shape_text_with_min_width(&block, &reader_style, f32::from(width), 40.0)
            })
            .find(|prepared| !prepared.hyphens.is_empty())
            .expect("at least one narrow measure should select a dictionary break");

        assert!(prepared.layout.len() > 1);
        assert!(
            prepared
                .hyphens
                .iter()
                .all(|hyphen| hyphen.line_index + 1 < prepared.layout.len())
        );
        assert!(!prepared.text.contains('\u{2010}'));
    }
    use rebook_publication::{
        Book, FixedPageTextReplacement, FixedPageTextReplacementSegment, FixedPageTextSpan,
        ImageBlock, ImageLength, Metadata, PublicationId, PublicationUrl, QuoteBlock,
        RasterResource, RenditionLayout, Resource, SeparatorBlock, SourceAnchor, SpineItemId,
        TableCell, TableRow, TocEntry,
    };

    struct EmptySource {
        book: Book,
    }

    impl EmptySource {
        fn new(id: &str) -> Self {
            Self {
                book: Book {
                    id: PublicationId::new(id).unwrap(),
                    metadata: Metadata::default(),
                    cover: None,
                    sections: vec![],
                    table_of_contents: vec![],
                },
            }
        }
    }

    impl BookSource for EmptySource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, _index: usize) -> Result<Section, PublicationError> {
            unreachable!()
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }

        fn raster_resource(
            &self,
            _href: &PublicationUrl,
        ) -> Result<Option<RasterResource>, PublicationError> {
            Ok(Some(RasterResource {
                width: 200,
                height: 100,
                pixels: Vec::new().into(),
            }))
        }
    }

    fn check_reshaped_line_ends(value: &str) -> bool {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("ligatures").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![],
                table_of_contents: vec![],
            },
        };
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(
            include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf").as_slice(),
        ))]);
        let text_style = TextStyle {
            language: rebook_publication::TextLanguage::EnglishUs,
            ..Default::default()
        };
        let block = Block::Text(TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: text_style,
                link: None,
            })],
            style: Default::default(),
            source: None,
        });
        let spans = vec![StyledRange {
            ruby: None,
            range: 0..value.len(),
            style: text_style,
            footnote_reference_group: 0,
            hyphenation_suppressed: false,
        }];
        let mut broke_ligature = false;
        let mut retained_ligature = false;
        for size in [16., 20., 28.] {
            let mut style = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                spread: SpreadMode::Single,
                horizontal_margin: 0.,
                ..Default::default()
            };
            style.typography.font_size = size;
            let mut natural = engine.build_text_layout(
                value,
                &spans,
                &[],
                "Literata",
                &style.typography,
                1.5,
                Rgba::BLACK,
                &[],
                rebook_publication::TextDirection::Auto,
            );
            natural.break_all_lines(None);
            let mut interiors = Vec::new();
            for line in natural.lines() {
                for run in line.runs() {
                    for cluster in run.clusters() {
                        if cluster.is_ligature_continuation() {
                            interiors.push(cluster.text_range().start);
                        }
                    }
                }
            }
            assert!(!interiors.is_empty());
            for width in [260, 500, 788, 800] {
                let result = engine
                    .layout_blocks(
                        &source,
                        std::slice::from_ref(&block),
                        LayoutViewport::new(width, 4000).unwrap(),
                        &style,
                    )
                    .unwrap();
                for page in result.pages {
                    for item in page.items {
                        if let PageItem::Text(t) = item {
                            if t.text.as_ref() != value {
                                continue;
                            }
                            assert_eq!(t.text.as_ref(), value);
                            for item in t.layout.inline_boxes() {
                                if item.kind == InlineBoxKind::OutOfFlow {
                                    broke_ligature |= interiors.contains(&item.index);
                                }
                            }
                            for line in t.layout.lines() {
                                retained_ligature |= line.runs().any(|run| {
                                    run.clusters().any(|cluster| cluster.is_ligature_start())
                                });
                                let mut glyph_end = 0.0_f32;
                                for item in line.items() {
                                    if let crate::text_layout::PositionedLayoutItem::GlyphRun(run) =
                                        item
                                    {
                                        for glyph in run.positioned_glyphs() {
                                            glyph_end = glyph_end.max(glyph.x + glyph.advance);
                                        }
                                    }
                                }
                                let metrics = line.metrics();
                                let actual = glyph_end - metrics.hanging_advance;
                                let measured =
                                    metrics.offset + metrics.advance - metrics.hanging_advance;
                                assert!(
                                    (actual - measured).abs() < 0.05,
                                    "font={size} width={width} actual={actual} measured={measured} text={}",
                                    &t.text[line.text_range()]
                                );
                                assert!(
                                    !line
                                        .runs()
                                        .find_map(|run| run
                                            .clusters()
                                            .next()
                                            .map(|c| c.is_ligature_continuation()))
                                        .unwrap_or(false)
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(retained_ligature, "unbroken ligatures must remain enabled");
        broke_ligature
    }

    #[test]
    fn discretionary_breaks_reshape_ligatures_and_match_actual_glyph_widths() {
        let text="An efficient office investigates diffraction and difficult scientific problems. Different officials discuss sufficient information about reflection, effective amplification and artificial interference. The office staff carefully compare findings and offer specific explanations for difficult effects. ".repeat(3);
        assert!(
            check_reshaped_line_ends(&text),
            "exercise a legal hyphenation point inside an original ligature"
        );
    }

    #[test]
    #[ignore = "requires TORTO_LINE_TEXT containing the local photographed paragraph"]
    fn local_photographed_ligature_line_ends() {
        let text = std::fs::read_to_string(std::env::var("TORTO_LINE_TEXT").unwrap()).unwrap();
        assert!(check_reshaped_line_ends(&text));
    }

    #[test]
    fn long_paragraph_is_split_into_multiple_pages() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::<TocEntry>::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(rebook_publication::TextRun {
                    text: "这是用于验证分页的数据。".repeat(500),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })],
            anchors: Vec::new(),
        };
        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 400).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        assert!(layout.pages.len() > 1);
    }

    #[test]
    fn selected_hyphens_are_emitted_as_source_free_text_items() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("hyphenation-test").unwrap(),
                metadata: Metadata {
                    languages: vec!["en-US".into()],
                    ..Metadata::default()
                },
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "Extraordinary typographical considerations improve international readability and representation.".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: None,
            })],
            anchors: Vec::new(),
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            horizontal_margin: 0.0,
            ..ReaderStyle::default()
        };
        let mut engine = LayoutEngine::new();
        let found = (100_u16..=240).step_by(5).find_map(|width| {
            let layout = engine
                .layout_section(
                    &source,
                    &section,
                    LayoutViewport::new(u32::from(width), 800).unwrap(),
                    &style,
                )
                .ok()?;
            layout.pages.iter().find_map(|page| {
                page.items.iter().find_map(|item| match item {
                    PageItem::Text(text) if text.text.as_ref() == "\u{2010}" => Some(text),
                    _ => None,
                })
            })?;
            Some(())
        });

        assert!(found.is_some());
    }

    #[test]
    fn standalone_line_break_adds_spacing_without_forcing_a_page() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("line-break-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let paragraph = |text: &str| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![paragraph("Before"), Block::LineBreak, paragraph("After")],
            anchors: Vec::new(),
        };
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        style.spread = SpreadMode::Scroll;
        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 400).unwrap(),
                &style,
            )
            .unwrap();

        assert_eq!(layout.pages.len(), 1);
        let text_origins = layout.pages[0]
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text.origin_y),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(text_origins.len(), 2);
        assert!(text_origins[1] - text_origins[0] > style.typography.font_size * 2.0);
    }

    #[test]
    fn printed_page_numbers_hide_in_unified_prose_and_keep_source_positions() {
        let source = EmptySource { book: Book { id: PublicationId::new("print-page-test").unwrap(), metadata: Metadata::default(), cover: None, sections: vec![], table_of_contents: vec![],
            },
        };
        let runs = [("Before ", InlineRole::Normal), ("42", InlineRole::PageMarker), ("after.", InlineRole::Normal),
        ];
        let blocks = vec![Block::Text(TextBlock { kind: TextBlockKind::Paragraph, content: runs.into_iter().map(|(text, role)| {
                    Inline::Text(TextRun { text: text.into(), link: None, style: TextStyle { inline_role: role, ..Default::default() },
                    })
                }).collect(), style: Default::default(), source: None,
        })];
        for unified in [false, true] {
            let style = ReaderStyle { typesetting: if unified { ReaderTypesetting::unified() } else { ReaderTypesetting::default() }, ..Default::default() };
            let layout = LayoutEngine::new().layout_blocks(&source, &blocks, LayoutViewport::new(600, 600).unwrap(), &style,
                ).unwrap();
            let text: String = layout.pages.iter().flat_map(|page| &page.items).filter_map(|item| match item { PageItem::Text(text) => Some(text.text.as_ref()), _ => None,
                }).collect();
            assert_eq!(text.contains("42"), !unified);
            assert_eq!(text.replace('\u{2060}', "").replace("42", ""), "Before after.");
            assert_eq!(text.chars().count(), "Before 42after.".chars().count());
        }
    }

    #[test]
    fn unified_typesetting_filters_body_separators_but_book_typesetting_preserves_them() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("separator-filter-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let paragraph = |text: &str| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })
        };
        let ornament = ImageBlock {
            decoration: None,
            ocr_text: None,
            formula_image: false,
            formula: None,
            href: PublicationUrl::parse("rule.png").unwrap(),
            alt: String::new(),
            style: ImageStyle::default(),
            source: None,
            text_layer: None,
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                paragraph("Before"),
                Block::Separator(SeparatorBlock {
                    kind: SeparatorKind::Symbols,
                    text: Some(TextBlock {
                        kind: TextBlockKind::Paragraph,
                        content: vec![Inline::Text(TextRun {
                            text: "* * *".into(),
                            style: TextStyle::default(),
                            link: None,
                        })],
                        style: BlockStyle::default(),
                        source: None,
                    }),
                    in_quote: false,
                    image: None,
                    style: BlockStyle::default(),
                }),
                Block::Separator(SeparatorBlock::spacing(
                    rebook_publication::BlockStyle::default(),
                )),
                Block::Separator(SeparatorBlock::rule()),
                Block::Separator(SeparatorBlock::ornament(ornament)),
                paragraph("After"),
            ],
            anchors: Vec::new(),
        };
        let viewport = LayoutViewport::new(600, 600).unwrap();
        let unified = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                viewport,
                &ReaderStyle {
                    typesetting: ReaderTypesetting::unified(),
                    ..ReaderStyle::default()
                },
            )
            .unwrap();
        assert!(
            unified
                .pages
                .iter()
                .flat_map(|page| &page.items)
                .all(|item| { !matches!(item, PageItem::Separator(_) | PageItem::Image(_)) })
        );

        let book = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &ReaderStyle::default())
            .unwrap();
        assert!(
            !unified
                .pages
                .iter()
                .flat_map(|p| &p.items)
                .any(|item| matches!(item,PageItem::Text(text) if text.text.as_ref()=="* * *"))
        );
        assert!(
            book.pages
                .iter()
                .flat_map(|p| &p.items)
                .any(|item| matches!(item,PageItem::Text(text) if text.text.as_ref()=="* * *"))
        );
        assert!(
            book.pages
                .iter()
                .flat_map(|page| &page.items)
                .any(|item| matches!(item, PageItem::Separator(_)))
        );
        assert!(
            book.pages
                .iter()
                .flat_map(|page| &page.items)
                .any(|item| matches!(item, PageItem::Image(_)))
        );
    }

    #[test]
    fn minimum_paragraph_gap_only_expands_consecutive_prose_spacing() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("paragraph-gap-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let paragraph = |text: &str| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle {
                    margin_before: 0.0,
                    margin_after: 0.0,
                    ..rebook_publication::BlockStyle::default()
                },
                source: None,
            })
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![paragraph("First paragraph"), paragraph("Second paragraph")],
            anchors: Vec::new(),
        };
        let style = ReaderStyle {
            minimum_paragraph_gap: 12.0,
            ..ReaderStyle::default()
        };
        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 400).unwrap(),
                &style,
            )
            .unwrap();
        let placements = layout.pages[0]
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        let first_line = placements[0].layout.get(0).unwrap();
        let first_bottom = placements[0].origin_y + first_line.metrics().block_max_coord;

        assert!((placements[1].origin_y - first_bottom - 12.0).abs() < 0.001);
    }

    #[test]
    fn paragraph_margin_starts_after_the_complete_last_line_box() {
        use crate::text_layout::{Cursor, Selection};
        use parley::layout::Affinity;

        let source = EmptySource {
            book: Book {
                id: PublicationId::new("paragraph-line-box-gap-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let paragraph = |text: &str, margin_after: f32| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle {
                    line_height: 2.0,
                    margin_before: 0.0,
                    margin_after,
                    ..rebook_publication::BlockStyle::default()
                },
                source: None,
            })
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                paragraph("翻译后的中文段落使用不同字体指标。", 12.0),
                paragraph("下一个段落", 0.0),
            ],
            anchors: Vec::new(),
        };
        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 400).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let placements = layout.pages[0]
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        let first_line = placements[0].layout.get(0).unwrap();
        let first_metrics = first_line.metrics();
        let first_line_box_bottom =
            placements[0].origin_y + first_metrics.block_min_coord + first_metrics.line_height;
        let second_line = placements[1].layout.get(0).unwrap();
        let second_top = placements[1].origin_y + second_line.metrics().block_min_coord;

        assert!((second_top - first_line_box_bottom - 12.0).abs() < 0.001);

        let first_selection = Selection::new(
            Cursor::from_byte_index(&placements[0].layout, 0, Affinity::Downstream),
            Cursor::from_byte_index(
                &placements[0].layout,
                placements[0].text.len(),
                Affinity::Upstream,
            ),
        );
        let first_highlight_bottom = first_selection
            .geometry(&placements[0].layout)
            .into_iter()
            .map(|(rect, _)| rect.y1 as f32 + placements[0].origin_y)
            .fold(f32::NEG_INFINITY, f32::max);
        let second_selection = Selection::new(
            Cursor::from_byte_index(&placements[1].layout, 0, Affinity::Downstream),
            Cursor::from_byte_index(
                &placements[1].layout,
                placements[1].text.len(),
                Affinity::Upstream,
            ),
        );
        let second_highlight_top = second_selection
            .geometry(&placements[1].layout)
            .into_iter()
            .map(|(rect, _)| rect.y0 as f32 + placements[1].origin_y)
            .fold(f32::INFINITY, f32::min);

        assert!((second_highlight_top - first_highlight_bottom - 12.0).abs() < 0.001);
    }

    #[test]
    fn inline_math_is_laid_out_as_a_non_text_raster_box() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("math-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![
                    Inline::Text(TextRun {
                        text: "Energy ".into(),
                        style: TextStyle::default(),
                        link: None,
                    }),
                    Inline::Math(MathRun {
                        original: None,
                        source: rebook_publication::MathSource::from_latex(r"E=mc^2".into()),
                        display: false,
                        size_scale: 1.0,
                    }),
                ],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 400).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let formula_count = layout
            .pages
            .iter()
            .flat_map(|page| page.items.iter())
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text.inline_images.len()),
                PageItem::Quote(_)
                | PageItem::FigureBody(_)
                | PageItem::Table(_)
                | PageItem::Image(_)
                | PageItem::Fixed(_)
                | PageItem::Separator(_) => None,
            })
            .sum::<usize>();
        assert_eq!(formula_count, 1);
    }

    #[test]
    fn table_captions_stay_with_edge_rows_across_pages() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("caption-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let text = |value: &str, kind| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        for rows in [1, 9, 25] {
            for height in [240, 360, 600] {
                let section = Section {
                    id: SpineItemId::new("chapter").unwrap(),
                    href: PublicationUrl::parse("chapter.xhtml").unwrap(),
                    anchors: Vec::new(),
                    blocks: vec![
                        Block::Text(text("Preceding prose. ", TextBlockKind::Paragraph)),
                        Block::Table(TableBlock {
                            visualization: None,
                            before: vec![text("Table 1. Results", TextBlockKind::Caption)],
                            after: vec![text("NOTE: Rounded values.", TextBlockKind::Paragraph)],
                            rows: (0..rows)
                                .map(|_| TableRow {
                                    cells: vec![TableCell {
                                        text: text("A measured value", TextBlockKind::Paragraph),
                                        authored_alignment: None,
                                        column_span: 1,
                                        row_span: 1,
                                        header: false,
                                    }],
                                })
                                .collect(),
                            source: None,
                        }),
                    ],
                };
                let style = ReaderStyle {
                    typesetting: ReaderTypesetting::unified(),
                    ..ReaderStyle::default()
                };
                let layout = LayoutEngine::new()
                    .layout_section(
                        &source,
                        &section,
                        LayoutViewport::new(480, height).unwrap(),
                        &style,
                    )
                    .unwrap();
                let chunks = layout
                    .pages
                    .iter()
                    .flat_map(|page| &page.items)
                    .filter_map(|item| match item {
                        PageItem::Table(table) => Some(table),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert!(!chunks.is_empty());
                for (index, chunk) in chunks.iter().enumerate() {
                    assert_eq!(chunk.continued_before, index > 0);
                    assert_eq!(chunk.continued_after, index + 1 < chunks.len());
                }
                let mut caption_count = 0;
                for page in &layout.pages {
                    for (index, item) in page.items.iter().enumerate() {
                        if let PageItem::Text(caption) = item {
                            if caption.text.starts_with("Table 1.") {
                                caption_count += 1;
                                assert!(
                                    page.items[index + 1..]
                                        .iter()
                                        .any(|item| matches!(item, PageItem::Table(_))),
                                    "title orphan: rows={rows} height={height}"
                                );
                            }
                            if caption.text.starts_with("NOTE:") {
                                caption_count += 1;
                                let table = page.items[..index]
                                    .iter()
                                    .rev()
                                    .find_map(|item| {
                                        if let PageItem::Table(table) = item {
                                            Some(table)
                                        } else {
                                            None
                                        }
                                    })
                                    .expect("note must share last table page");
                                assert!(caption.origin_y >= table.y + table.height);
                                assert!(
                                    caption.layout.get(0).unwrap().metrics().offset.abs() < 0.1,
                                    "notes are left aligned"
                                );
                            }
                        }
                    }
                }
                assert_eq!(caption_count, 2);
            }
        }
    }

    #[test]
    fn unified_tables_adapt_columns_wrap_and_center_cell_content() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("adaptive-table-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let cell = |text: &str| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            },
            authored_alignment: None,
            column_span: 1,
            row_span: 1,
            header: false,
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Table(TableBlock {
                visualization: None,
                before: Vec::new(),
                after: Vec::new(),
                rows: vec![TableRow {
                    cells: vec![
                        cell("ID"),
                        cell(
                            "A substantially longer description that must wrap inside its adaptive column.",
                        ),
                    ],
                }],
                source: None,
            })],
            anchors: Vec::new(),
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(420, 360).unwrap(),
                &style,
            )
            .unwrap();
        let table = layout
            .pages
            .iter()
            .flat_map(|page| &page.items)
            .find_map(|item| match item {
                PageItem::Table(table) => Some(table),
                _ => None,
            })
            .expect("table should be laid out");
        let [short, long] = table.cells.as_slice() else {
            panic!("expected two cells");
        };
        assert!(short.width < long.width);
        let short_text = short.text.as_ref().expect("short cell should have text");
        let long_text = long.text.as_ref().expect("long cell should have text");
        assert!(long_text.layout.len() > 1, "long content should wrap");
        assert!(
            short_text
                .layout
                .get(0)
                .is_some_and(|line| line.metrics().offset > 0.0),
            "short content should be horizontally centered"
        );
        assert!(
            short_text.origin_y > long_text.origin_y,
            "short content should be vertically centered beside wrapped content"
        );
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "the table fixture verifies spans, formula layout, and pagination together"
    )]
    fn structured_tables_keep_spans_formulas_and_safe_page_breaks() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("table-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let cell = |text: &str, column_span, row_span, header| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            },
            authored_alignment: None,
            column_span,
            row_span,
            header,
        };
        let mut rows = vec![TableRow {
            cells: vec![cell("Header", 2, 1, true)],
        }];
        rows.push(TableRow {
            cells: vec![cell("Merged", 1, 2, false), cell("$", 1, 1, false)],
        });
        rows.push(TableRow {
            cells: vec![TableCell {
                text: TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Math(MathRun {
                        original: None,
                        source: rebook_publication::MathSource::from_latex("E=mc^2".into()),
                        display: false,
                        size_scale: 1.0,
                    })],
                    style: rebook_publication::BlockStyle::default(),
                    source: None,
                },
                authored_alignment: None,
                column_span: 1,
                row_span: 1,
                header: false,
            }],
        });
        rows.extend((0..12).map(|index| TableRow {
            cells: vec![
                cell(&format!("row {index}"), 1, 1, false),
                cell("value", 1, 1, false),
            ],
        }));
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Table(TableBlock {
                visualization: None,
                before: Vec::new(),
                after: Vec::new(),
                rows,
                source: None,
            })],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 240).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let tables = layout
            .pages
            .iter()
            .flat_map(|page| page.items.iter())
            .filter_map(|item| match item {
                PageItem::Table(table) => Some(table),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(tables.len() > 1, "long table should paginate");
        let header = tables[0]
            .cells
            .iter()
            .find(|cell| cell.header)
            .expect("header cell should be retained");
        let regular = tables
            .iter()
            .flat_map(|table| &table.cells)
            .find(|cell| !cell.header && cell.width < header.width)
            .expect("regular-width cell should exist");
        assert!((header.width - regular.width * 2.0).abs() < 0.1);
        assert!(tables.iter().any(|table| {
            table.cells.iter().any(|cell| {
                cell.text
                    .as_ref()
                    .is_some_and(|text| !text.inline_images.is_empty())
            })
        }));
        assert!(tables.iter().all(|table| {
            table
                .cells
                .iter()
                .all(|cell| cell.y + cell.height <= table.y + table.height + 0.1)
        }));
    }

    #[test]
    fn block_media_uses_the_dominant_paragraph_measure() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("media-measure-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let paragraph_style = rebook_publication::BlockStyle {
            margin_start: 32.0,
            ..rebook_publication::BlockStyle::default()
        };
        let text_block = |text: &str| TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: paragraph_style.clone(),
            source: None,
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(text_block("Body paragraph")),
                Block::Table(TableBlock {
                    visualization: None,
                    before: Vec::new(),
                    after: Vec::new(),
                    rows: vec![TableRow {
                        cells: vec![TableCell {
                            text: text_block("Cell"),
                            authored_alignment: None,
                            column_span: 1,
                            row_span: 1,
                            header: false,
                        }],
                    }],
                    source: None,
                }),
                Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: PublicationUrl::parse("figure.png").unwrap(),
                    alt: "Figure".into(),
                    style: ImageStyle {
                        width: Some(ImageLength::Fraction(1.0)),
                        ..ImageStyle::default()
                    },
                    source: None,
                    text_layer: None,
                }),
            ],
            anchors: Vec::new(),
        };
        let viewport = LayoutViewport::new(600, 500).unwrap();
        let style = ReaderStyle::default();
        let geometry = resolve_page_geometry(600.0, 500.0, &style);
        let layout = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &style)
            .unwrap();
        let items = layout.pages.iter().flat_map(|page| &page.items);
        let mut text_x = None;
        let mut table_bounds = None;
        let mut image_bounds = None;
        for item in items {
            match item {
                PageItem::Text(text) => {
                    text_x.get_or_insert(text.origin_x);
                }
                PageItem::Table(table) => {
                    let first = table.cells.first().unwrap();
                    table_bounds = Some((first.x, first.x + first.width));
                }
                PageItem::Image(image) => {
                    image_bounds = Some((image.x, image.x + image.width));
                }
                PageItem::Quote(_) => {}
                PageItem::FigureBody(_) => {}
                PageItem::Fixed(_) | PageItem::Separator(_) => {}
            }
        }
        let expected_left = geometry.left + 32.0;
        let expected_right = geometry.left + geometry.width;
        assert!((text_x.unwrap() - expected_left).abs() < 0.001);
        let (table_left, table_right) = table_bounds.unwrap();
        assert!((table_left - expected_left).abs() < 0.001);
        assert!((table_right - expected_right).abs() < 0.001);
        let (image_left, image_right) = image_bounds.unwrap();
        assert!((image_left - expected_left).abs() < 0.001);
        assert!((image_right - expected_right).abs() < 0.001);
    }

    #[test]
    fn block_start_fraction_tracks_the_available_content_width() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let text_block = |text: &str, style| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(rebook_publication::TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style,
                source: None,
            })
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                text_block("Top-level entry", rebook_publication::BlockStyle::default()),
                text_block(
                    "Nested entry",
                    rebook_publication::BlockStyle {
                        margin_start: 12.0,
                        margin_start_fraction: 0.1,
                        ..rebook_publication::BlockStyle::default()
                    },
                ),
            ],
            anchors: Vec::new(),
        };
        let viewport = LayoutViewport::new(600, 400).unwrap();
        let reader_style = ReaderStyle::default();
        let content_width = resolve_page_geometry(600.0, 400.0, &reader_style).width;
        let layout = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &reader_style)
            .unwrap();
        let origins = layout.pages[0]
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text.origin_x),
                PageItem::Quote(_) | PageItem::FigureBody(_)
                | PageItem::Table(_)
                | PageItem::Image(_)
                | PageItem::Fixed(_)
                | PageItem::Separator(_) => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(origins.len(), 2);
        let expected_offset = 12.0 + content_width * 0.1;
        assert!(((origins[1] - origins[0]) - expected_offset).abs() < 0.001);
    }

    #[test]
    fn double_spread_emits_independent_logical_pages_for_composition() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(rebook_publication::TextRun {
                    text: "双栏分页应当把连续内容放进同一屏幕的左右页面。".repeat(500),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })],
            anchors: Vec::new(),
        };
        let viewport = LayoutViewport::new(900, 700).unwrap();
        let single = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                viewport,
                &ReaderStyle {
                    spread: SpreadMode::Single,
                    ..ReaderStyle::default()
                },
            )
            .unwrap();
        let double = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                viewport,
                &ReaderStyle {
                    spread: SpreadMode::Double,
                    ..ReaderStyle::default()
                },
            )
            .unwrap();

        assert_eq!(single.visible_pages, 1);
        assert_eq!(double.visible_pages, 2);
        assert!(double.pages.len() >= 2);
        let first_origin = double.pages[0]
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Text(text) => Some(text.origin_x),
                _ => None,
            })
            .expect("first logical page should contain text");
        let second_origin = double.pages[1]
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Text(text) => Some(text.origin_x),
                _ => None,
            })
            .expect("second logical page should contain text");
        assert!((first_origin - second_origin).abs() < f32::EPSILON);
        assert!(double.continuation_offset_x > 0.0);
    }

    #[test]
    fn image_css_dimensions_are_resolved_and_aspect_ratio_is_preserved() {
        let viewport = LayoutViewport::new(400, 500).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 0.0,
                top: 0.0,
                width: 400.0,
                bottom: 500.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_image(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 800,
                height: 600,
                pixels: Vec::new().into(),
            },
            ImageStyle {
                width: Some(ImageLength::Fraction(0.8)),
                max_width: Some(ImageLength::Pixels(250.0)),
                ..ImageStyle::default()
            },
            None,
            None,
        );

        let pages = paginator.finish();
        let PageItem::Image(image) = &pages[0].items[0] else {
            panic!("expected an image placement");
        };
        assert!((image.width - 250.0).abs() < 0.001);
        assert!((image.height - 187.5).abs() < 0.001);
        assert!((image.x - 75.0).abs() < 0.001);
    }

    #[test]
    fn image_percentages_resolve_inside_flattened_container_constraints() {
        let viewport = LayoutViewport::new(1000, 700).unwrap();
        let paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 0.0,
                top: 0.0,
                width: 1000.0,
                bottom: 700.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        let image = RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: 800,
            height: 600,
            pixels: Vec::new().into(),
        };
        let style = ImageStyle {
            width: Some(ImageLength::Fraction(0.8)),
            max_width: Some(ImageLength::Fraction(0.5)),
            container_width: Some(rebook_publication::ImageContainerWidth {
                fraction: Some(0.6),
                pixels: Some(400.0),
            }),
            ..ImageStyle::default()
        };
        let (width, height) = paginator.image_display_size(&image, style);
        assert!((width - 200.0).abs() < 0.001);
        assert!((height - 150.0).abs() < 0.001);
        let (width, height) = paginator.image_display_size(
            &image,
            ImageStyle {
                width: None,
                max_width: None,
                ..style
            },
        );
        // Auto-sized replaced content can overflow a narrower containing block.
        assert!((width - 800.0).abs() < 0.001);
        assert!((height - 600.0).abs() < 0.001);
    }

    #[test]
    fn image_after_zero_margin_text_keeps_a_minimum_block_gap() {
        let image_href = PublicationUrl::parse("images/figure.png").unwrap();
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("image-gap-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(rebook_publication::TextRun {
                        text: "Text immediately before a figure.".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: rebook_publication::BlockStyle {
                        margin_after: 0.0,
                        ..rebook_publication::BlockStyle::default()
                    },
                    source: None,
                }),
                Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: image_href,
                    alt: "Figure".into(),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                }),
            ],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let [PageItem::Text(text), PageItem::Image(image)] = layout.pages[0].items.as_slice()
        else {
            panic!("expected text followed by an image");
        };
        let last_line = text.layout.get(text.lines.end - 1).unwrap();
        let metrics = last_line.metrics();
        let text_bottom = text.origin_y
            + metrics
                .block_max_coord
                .max(metrics.block_min_coord + metrics.line_height);

        assert!((image.y - text_bottom - IMAGE_BLOCK_GAP).abs() < 0.001);
    }

    #[test]
    fn unified_figure_keeps_image_and_caption_together_with_semantic_spacing() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("figure-caption-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Figure(rebook_publication::FigureBlock {
                body: Vec::new(),
                images: vec![ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: PublicationUrl::parse("images/figure.png").unwrap(),
                    alt: "Figure".into(),
                    style: ImageStyle {
                        margin_after: 30.0,
                        ..ImageStyle::default()
                    },
                    source: None,
                    text_layer: None,
                }],
                captions: vec![TextBlock {
                    kind: TextBlockKind::Caption,
                    content: vec![Inline::Text(TextRun {
                        text: "A concise figure caption".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: rebook_publication::BlockStyle::default(),
                    source: None,
                }],
                caption_position: CaptionPosition::After,
                style: rebook_publication::BlockStyle::default(),
                source: None,
            })],
            anchors: Vec::new(),
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &style,
            )
            .unwrap();
        let [PageItem::Image(image), PageItem::Text(caption)] = layout.pages[0].items.as_slice()
        else {
            panic!("expected one grouped image and caption");
        };
        let first = caption.layout.get(caption.lines.start).unwrap();
        let caption_top = caption.origin_y + first.metrics().block_min_coord;
        let expected_gap = style.typography.font_size * style.typesetting.caption_gap_em;
        assert!((caption_top - (image.y + image.height) - expected_gap).abs() < 0.01);
        assert!(
            first.metrics().offset > 0.0,
            "a short unified caption should be centered"
        );
    }

    #[test]
    fn chart_availability_does_not_reserve_a_control_row_between_media_and_captions() {
        use rebook_publication::TableVisualization;
        let source = EmptySource::new("chart-caption-spacing");
        let text = |value: &str| TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![Inline::Text(TextRun { text: value.into(), style: Default::default(), link: None })],
            style: BlockStyle { margin_after: 80.0, ..Default::default() }, source: None,
        };
        let cell = |value| TableCell { text: text(value), authored_alignment: None,
            column_span: 1, row_span: 1, header: false };
        let table = TableBlock {
            visualization: None, before: vec![text("Table 2-1 Results")], after: vec![text("Source: Authors.")],
            rows: vec![TableRow { cells: vec![cell("A"), cell("B")] }, TableRow { cells: vec![cell("1"), cell("2")] }],
            source: None,
        };
        let anchor = SourceAnchor { spine: SpineItemId::new("chapter").unwrap(), node: "table".into(), text_offset: 0 };
        let root = SourceRange { start: anchor.clone(), end: anchor };
        for unified in [false, true] {
            for size in [16.0, 20.0, 32.0] {
                for width in [360, 900] {
                    let mut style = ReaderStyle { spread: SpreadMode::Single,
                        typesetting: if unified { ReaderTypesetting::unified() } else { ReaderTypesetting::default() },
                        ..Default::default() };
                    style.typography.font_size = size;
                    let viewport = LayoutViewport::new(width, 1600).unwrap();
                    let geometry = |pages: &[PageLayout]| pages.iter().flat_map(|p| &p.items).map(|item| match item {
                        PageItem::Text(t) => ("text", t.origin_y, t.layout.get(t.lines.end - 1).unwrap().metrics().block_max_coord),
                        PageItem::Table(t) => ("table", t.y, t.height),
                        PageItem::Image(i) => ("image", i.y, i.height),
                        _ => panic!("unexpected media decoration"),
                    }).collect::<Vec<_>>();
                    for captions in [false, true] {
                        let mut authored = table.clone();
                        if !captions { authored.before.clear(); authored.after.clear(); }
                        let baseline = LayoutEngine::new().layout_blocks(&source, &[Block::Table(authored.clone())], viewport, &style).unwrap();
                        authored.visualization = Some(TableVisualization { root: root.clone(), href: Some(PublicationUrl::parse("chart.png").unwrap()), active: false });
                        let available = LayoutEngine::new().layout_blocks(&source, &[Block::Table(authored.clone())], viewport, &style).unwrap();
                        assert_eq!(geometry(&baseline.pages), geometry(&available.pages),
                            "Adding a chart must not move the table or its captions");
                        if unified && captions {
                            let gap = size * style.typesetting.caption_gap_em;
                            for active in [false, true] {
                                authored.visualization.as_mut().unwrap().active = active;
                                let result = LayoutEngine::new().layout_blocks(&source, &[Block::Table(authored.clone())], viewport, &style).unwrap();
                                let [PageItem::Text(before), media, PageItem::Text(after)] = result.pages[0].items.as_slice() else { panic!("caption / media / credit"); };
                                let (top, bottom) = match media { PageItem::Table(t) => (t.y, t.y+t.height), PageItem::Image(i) => (i.y, i.y+i.height), _=>panic!() };
                                let metrics = before.layout.get(before.lines.end-1).unwrap().metrics();
                                let caption_bottom = before.origin_y + metrics.block_max_coord.max(metrics.block_min_coord+metrics.line_height);
                                let credit_top = after.origin_y + after.layout.get(after.lines.start).unwrap().metrics().block_min_coord;
                                assert!((top-caption_bottom-gap).abs()<0.01, "active={active}: caption spacing must follow the shared profile");
                                assert!((credit_top-bottom-gap).abs()<0.01, "active={active}: credit spacing must follow the shared profile");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn image_table_places_caption_before_image_and_notes_after_in_both_modes() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("image-table-notes-test").unwrap(),
                metadata: Metadata::default(), cover: None, sections: Vec::new(), table_of_contents: Vec::new(),
            },
        };
        let text = |value: &str, kind| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun { text: value.into(), style: TextStyle::default(), link: None,
            })],
            style: BlockStyle::default(), source: None,
        };
        let block = Block::Figure(rebook_publication::FigureBlock {
            body: Vec::new(),
            images: vec![ImageBlock {
                decoration: None,
                ocr_text: None, formula_image: false, formula: None,
                href: PublicationUrl::parse("table.png").unwrap(), alt: "Table".into(),
                style: ImageStyle::default(), source: None, text_layer: None,
            }],
            captions: vec![text("Table 1. Results", TextBlockKind::Caption), text("Source: First author.", TextBlockKind::Paragraph),
            ],
            caption_position: CaptionPosition::Split(1), style: BlockStyle::default(), source: None,
        });
        for typesetting in [ReaderTypesetting::default(), ReaderTypesetting::unified()] {
            let style = ReaderStyle { typesetting, ..Default::default() };
            let result = LayoutEngine::new().layout_blocks(&source, std::slice::from_ref(&block), LayoutViewport::new(800, 600).unwrap(), &style,
                ).unwrap();
            let [PageItem::Text(before), PageItem::Image(image), PageItem::Text(after),
            ] = result.pages[0].items.as_slice() else { panic!("caption / image / source"); };
            assert!(before.text.contains("Table 1"));
            assert!(after.text.contains("Source:"));
            assert!(before.origin_y < image.y && image.y + image.height < after.origin_y);
        }
    }

    #[test]
    fn inferred_adjacent_caption_is_grouped_only_by_unified_typesetting() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("inferred-caption-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: PublicationUrl::parse("images/figure.png").unwrap(),
                    alt: "Figure".into(),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                }),
                Block::Text(TextBlock {
                    kind: TextBlockKind::Caption,
                    content: vec![Inline::Text(TextRun {
                        text: "Figure 1. A leaf.".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: BlockStyle::default(),
                    source: None,
                }),
            ],
            anchors: Vec::new(),
        };
        let classic_style = ReaderStyle::default();
        let unified_style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let viewport = LayoutViewport::new(400, 500).unwrap();

        let classic = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &classic_style)
            .unwrap();
        let unified = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &unified_style)
            .unwrap();
        let [PageItem::Image(_), PageItem::Text(classic_caption)] =
            classic.pages[0].items.as_slice()
        else {
            panic!("classic typesetting should preserve the two authored blocks");
        };
        let [
            PageItem::Image(unified_image),
            PageItem::Text(unified_caption),
        ] = unified.pages[0].items.as_slice()
        else {
            panic!("unified typesetting should lay out one inferred figure and caption");
        };
        let classic_line = classic_caption
            .layout
            .get(classic_caption.lines.start)
            .unwrap();
        let unified_line = unified_caption
            .layout
            .get(unified_caption.lines.start)
            .unwrap();
        assert!(classic_line.metrics().offset.abs() < 0.001);
        assert!(unified_line.metrics().offset > 0.0);
        let unified_caption_top = unified_caption.origin_y + unified_line.metrics().block_min_coord;
        let expected_gap =
            unified_style.typography.font_size * unified_style.typesetting.caption_gap_em;
        assert!(
            (unified_caption_top - (unified_image.y + unified_image.height) - expected_gap).abs()
                < 0.01
        );
    }

    #[test]
    fn media_sources_right_align_one_line_and_left_align_multiple_lines() {
        let source = EmptySource::new("source-alignment");
        let mut engine = LayoutEngine::new();
        let style = ReaderStyle { typesetting: ReaderTypesetting::unified(), ..Default::default() };
        let source_block = |text: &str| TextBlock {
            kind: TextBlockKind::QuoteAttribution,
            content: vec![Inline::Text(TextRun { text: text.into(), style: Default::default(), link: None,
            })],
            style: BlockStyle { authored_alignment: Some(TextAlignment::Center), align: TextAlignment::Center, ..Default::default() }, source: None,
        };
        let short = source_block("Source: A.");
        let long = source_block("Source: A very long photograph credit with authors, publisher and licensing information that needs several lines.",
        );
        let mut forced = short.clone();
        forced.content.extend([Inline::Break, Inline::Text(TextRun { text: "A second credit.".into(), style: Default::default(), link: None,
            }),
        ]);
        for (text, expected) in [(&short, TextAlignment::End), (&long, TextAlignment::Start), (&forced, TextAlignment::Start),
        ] {
            let (_, resolved) = engine.shape_figure_caption(&source, text, &style, 200.0, true, false).unwrap();
            assert_eq!(resolved.style.align, expected);
        }
        let (_, authored) = engine.shape_figure_caption(&source, &short, &ReaderStyle::default(), 200.0, false, false,
            ).unwrap();
        assert_eq!(authored.style.align, TextAlignment::Center);
        let blocks = [Block::Text(short.clone()), Block::Text(long.clone())];
        let layout = engine.layout_blocks(&source, &blocks, LayoutViewport::new(500, 1000).unwrap(), &style,
            ).unwrap();
        let texts: Vec<_> = layout.pages.iter().flat_map(|page| &page.items).filter_map(|item| {
                if let PageItem::Text(t)=item {Some(t)}else{None
                }
            }).collect();
        // A multi-paragraph source uses left alignment as one multi-line group.
        assert!(texts.iter().all(|text| {
            text.layout.get(text.lines.start).unwrap().metrics().offset.abs() < 0.01
        }));
        let caption = TextBlock { kind: TextBlockKind::Caption, ..source_block("Figure 1 Short caption") };
        let parts = [caption, short];
        let group = engine.shape_figure_captions(&source, &parts, &style, 500.0, true).unwrap();
        assert_eq!(group[0].1.style.align, TextAlignment::Center);
        assert_eq!(group[1].1.style.align, TextAlignment::End);
    }

    #[test]
    fn unified_figure_captions_center_short_text_and_left_align_natural_wraps() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("caption-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let caption = |text: &str| TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: None,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        let mut engine = LayoutEngine::new();

        let short = caption("Figure 1. A leaf.");
        let (short, _) = engine
            .shape_figure_caption(&source, &short, &style, 320.0, true, false)
            .unwrap();
        assert_eq!(short.layout.len(), 1);
        assert!(
            short
                .layout
                .get(0)
                .is_some_and(|line| line.metrics().offset > 0.0),
            "single-line caption should be centered"
        );

        let long = caption(
            "Figure 2. A deliberately long caption that wraps across several lines at this width.",
        );
        let (long, _) = engine
            .shape_figure_caption(&source, &long, &style, 180.0, true, false)
            .unwrap();
        assert!(long.layout.len() > 1);
        assert!(
            (0..long.layout.len()).all(|index| long.layout.get(index).is_some_and(|line| line
                .metrics()
                .offset
                .abs()
                < 0.01)),
            "multi-line caption should be left aligned"
        );
        assert!(
            long.layout
                .lines()
                .take(long.layout.len().saturating_sub(1))
                .all(|line| (line.metrics().inline_max_coord - 180.0).abs() < 0.01),
            "multi-line caption should use optimized full-measure breaks"
        );
        assert!(
            long.layout
                .lines()
                .take(long.layout.len().saturating_sub(1))
                .all(|line| linebreak::parley::positioned_line_content_end(line) >= 179.0),
            "optimized caption lines should visually fill the shared measure"
        );
        let mut with_symbol = caption(
            "Figure 3. A long description with an inline symbol and trailing text that wraps.",
        );
        with_symbol.content.push(Inline::Image(Box::new(
            rebook_publication::InlineImageRun {
                image: ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: PublicationUrl::parse("symbol.png").unwrap(),
                    alt: String::new(),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                },
                size_scale: 1.0,
                intrinsic_sizing: false,
                vertical_align: InlineImageAlignment::Middle,
                presentation: true,
            },
        )));
        let (prepared, resolved) = engine
            .shape_figure_caption(&source, &with_symbol, &style, 180.0, true, false)
            .unwrap();
        assert!(prepared.layout.len() > 1);
        assert_eq!(prepared.inline_images.len(), 1);
        assert_eq!(resolved.style.align, TextAlignment::Start);
        assert_eq!(resolved.style.indent, 0.0);
    }

    #[test]
    fn semantic_quote_alignment_is_only_applied_in_unified_typesetting() {
        let mut block = TextBlock {
            kind: TextBlockKind::Blockquote,
            content: vec![Inline::Text(TextRun {
                text: "A quoted passage.".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle {
                align: TextAlignment::Center,
                authored_alignment: Some(TextAlignment::Center),
                ..BlockStyle::default()
            },
            source: None,
        };
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for alignment in [
            TextAlignment::Start,
            TextAlignment::Center,
            TextAlignment::End,
            TextAlignment::Justify,
        ] {
            block.style.semantic_alignment = Some(alignment);
            assert_eq!(
                resolve_text_block(&block, &style, TextContext::Flow)
                    .style
                    .align,
                if alignment == TextAlignment::Start {
                    TextAlignment::Justify
                } else {
                    alignment
                }
            );
        }
        block.style.semantic_alignment = None;
        assert_eq!(
            resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .align,
            TextAlignment::Center
        );
        block.style.semantic_alignment = Some(TextAlignment::Start);
        style.typesetting.mode = TypesettingMode::Book;
        assert_eq!(
            resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .align,
            TextAlignment::Center
        );
        style.typesetting.mode = TypesettingMode::Unified;
        block.kind = TextBlockKind::Paragraph;
        assert_eq!(
            resolve_text_block(&block, &style, TextContext::Flow)
                .style
                .align,
            TextAlignment::Center
        );
    }

    #[test]
    fn authored_image_margin_larger_than_the_default_gap_is_preserved() {
        let viewport = LayoutViewport::new(400, 500).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 460.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_separator();
        paginator.push_image(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 100,
                pixels: Vec::new().into(),
            },
            ImageStyle {
                margin_before: 25.0,
                ..ImageStyle::default()
            },
            None,
            None,
        );

        let pages = paginator.finish();
        let [PageItem::Separator(separator), PageItem::Image(image)] = pages[0].items.as_slice()
        else {
            panic!("expected a separator followed by an image");
        };

        assert!((image.y - (separator.y + 1.0) - 25.0).abs() < 0.001);
    }

    #[test]
    fn caption_fragments_share_alignment_without_changing_authored_book_styles() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("caption-fragments").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![],
                table_of_contents: vec![],
            },
        };
        let captions = [
            "A short first line",
            "and a short second line",
            "Figure 1. A longer description that wraps across multiple lines in the caption area.",
        ]
        .map(|text| TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle {
                align: TextAlignment::Center,
                ..BlockStyle::default()
            },
            source: None,
        });
        let mut engine = LayoutEngine::new();
        let mut style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };
        for (group, width, alignment) in [
            (&captions[..2], 240.0, TextAlignment::Center),
            (&captions[..], 240.0, TextAlignment::Start),
            (&captions[..], 1600.0, TextAlignment::Center),
            (&captions[..2], 90.0, TextAlignment::Start),
        ] {
            let shaped = engine
                .shape_figure_captions(&source, group, &style, width, true)
                .unwrap();
            assert!(shaped.iter().all(|(text, resolved)| {
                resolved.style.align == alignment
                    && content_visible_lines(text).all(|index| {
                        let offset = text.layout.get(index).unwrap().metrics().offset;
                        if alignment == TextAlignment::Center {
                            offset > 0.0
                        } else {
                            offset.abs() < 0.01
                        }
                    })
            }));
        }
        let single = engine
            .shape_figure_captions(&source, &captions[..1], &style, 400.0, true)
            .unwrap();
        assert!(single[0].0.layout.lines().next().unwrap().metrics().offset > 0.0);
        style.typesetting.mode = TypesettingMode::Book;
        let authored = engine
            .shape_figure_captions(&source, &captions, &style, 240.0, false)
            .unwrap();
        assert!(
            authored
                .iter()
                .all(|(_, resolved)| resolved.style.align == TextAlignment::Center)
        );
        assert!(
            captions
                .iter()
                .all(|caption| caption.style.align == TextAlignment::Center)
        );
    }

    #[test]
    fn ordinary_captions_use_automatic_alignment_despite_author_declarations() {
        let source = EmptySource::new("ordinary-caption-alignment");
        let mut engine = LayoutEngine::new();
        for alignment in [
            TextAlignment::Start,
            TextAlignment::Center,
            TextAlignment::End,
            TextAlignment::Justify,
        ] {
            // A bold label plus normal prose is not a compound caption.
            let caption = TextBlock {
                kind: TextBlockKind::Caption,
                content: vec![
                    Inline::Text(TextRun {
                        text: "Figure 16. ".into(),
                        style: TextStyle {
                            bold: true,
                            ..Default::default()
                        },
                        link: None,
                    }),
                    Inline::Text(TextRun {
                        text: "A cold room warms quickly to the thermostat setting.".into(),
                        style: TextStyle::default(),
                        link: None,
                    }),
                ],
                style: BlockStyle {
                    align: alignment,
                    authored_alignment: Some(alignment),
                    ..Default::default()
                },
                source: None,
            };
            let original = caption.clone();
            for strategy in [LineBreakStrategy::Greedy, LineBreakStrategy::Optimized] {
                let mut style = ReaderStyle {
                    typesetting: ReaderTypesetting::unified(),
                    ..Default::default()
                };
                style.typesetting.line_break_strategy = strategy;
                for (width, expected) in [
                    (1600.0, TextAlignment::Center),
                    (160.0, TextAlignment::Start),
                ] {
                    let (prepared, resolved) = engine
                        .shape_figure_caption(&source, &caption, &style, width, true, false)
                        .unwrap();
                    assert_eq!(resolved.style.align, expected);
                    assert_eq!(caption_has_natural_wrap(&prepared), width == 160.0);
                    assert!(content_visible_lines(&prepared).all(|index| {
                        let offset = prepared.layout.get(index).unwrap().metrics().offset;
                        if expected == TextAlignment::Center {
                            offset > 0.0
                        } else {
                            offset.abs() < 0.01
                        }
                    }));
                }
                style.typesetting.mode = TypesettingMode::Book;
                let (_, resolved) = engine
                    .shape_figure_caption(&source, &caption, &style, 1600.0, false, false)
                    .unwrap();
                assert_eq!(resolved.style.align, alignment);
            }
            assert_eq!(caption, original);
        }
    }

    #[test]
    fn caption_author_alignment_survives_hard_breaks_and_natural_wraps() {
        let source = EmptySource::new("caption-author-alignment");
        let run = |text: &str| {
            Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })
        };
        let mut engine = LayoutEngine::new();
        for alignment in [
            TextAlignment::Start,
            TextAlignment::Center,
            TextAlignment::End,
            TextAlignment::Justify,
        ] {
            let caption = TextBlock {
                kind: TextBlockKind::Caption,
                content: vec![
                    run("A leaf."),
                    Inline::Break,
                    run(
                        "A much longer authored line describing the leaf and its appearance in detail.",
                    ),
                ],
                style: BlockStyle {
                    align: alignment,
                    authored_alignment: Some(alignment),
                    logical_alignment: false,
                    ..Default::default()
                },
                source: None,
            };
            let original = caption.clone();
            for strategy in [LineBreakStrategy::Greedy, LineBreakStrategy::Optimized] {
                let mut style = ReaderStyle {
                    typesetting: ReaderTypesetting::unified(),
                    ..Default::default()
                };
                style.typesetting.line_break_strategy = strategy;
                for width in [160.0, 1600.0] {
                    let (prepared, resolved) = engine
                        .shape_figure_caption(&source, &caption, &style, width, true, false)
                        .unwrap();
                    assert_eq!(resolved.style.align, alignment);
                    assert!(!resolved.style.logical_alignment);
                    assert_eq!(
                        prepared.text.as_ref(),
                        "A leaf.\nA much longer authored line describing the leaf and its appearance in detail."
                    );
                    assert_eq!(caption_has_natural_wrap(&prepared), width == 160.0);
                    if alignment == TextAlignment::Start {
                        assert!(
                            prepared
                                .layout
                                .lines()
                                .all(|line| line.metrics().offset.abs() < 0.01)
                        );
                    } else if matches!(alignment, TextAlignment::Center | TextAlignment::End) {
                        assert!(prepared.layout.get(0).unwrap().metrics().offset > 0.0);
                    }
                }
            }
            assert_eq!(caption, original);
        }
    }

    #[test]
    fn compound_captions_keep_author_parts_independent_of_automatic_parts() {
        let source = EmptySource::new("caption-mixed-alignment");
        let caption = |text: &str, alignment: Option<TextAlignment>| TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle {
                authored_alignment: alignment,
                align: alignment.unwrap_or(TextAlignment::Start),
                ..Default::default()
            },
            source: None,
        };
        let captions = [
            caption(
                "A deliberately long centered title describing this illustration across several lines.",
                Some(TextAlignment::Center),
            ),
            caption("Left label.", Some(TextAlignment::Start)),
            caption("Auto label.", None),
            caption(
                "An automatic description that needs several lines at a narrow width.",
                None,
            ),
        ];
        let original = captions.clone();
        let mut engine = LayoutEngine::new();
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        for (parts, width, expected_auto) in [
            (&captions[..3], 180.0, TextAlignment::Center),
            (&captions[..], 180.0, TextAlignment::Start),
            (&captions[..], 1600.0, TextAlignment::Center),
        ] {
            let shaped = engine
                .shape_figure_captions(&source, parts, &style, width, true)
                .unwrap();
            assert_eq!(shaped[0].1.style.align, TextAlignment::Center);
            assert_eq!(shaped[1].1.style.align, TextAlignment::Start);
            assert!(
                shaped[2..]
                    .iter()
                    .all(|(_, resolved)| resolved.style.align == expected_auto)
            );
        }
        let mut note = caption("Source: example.", Some(TextAlignment::End));
        note.kind = TextBlockKind::Paragraph;
        let (_, resolved) = engine
            .shape_figure_caption(&source, &note, &style, 180.0, true, false)
            .unwrap();
        assert_eq!(resolved.style.align, TextAlignment::End);
        assert_eq!(captions, original);
    }

    #[test]
    fn authored_caption_breaks_center_until_one_authored_line_wraps() {
        let source = EmptySource::new("caption-authored-breaks");
        let text = |value: &str| {
            Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })
        };
        let caption = TextBlock {
            kind: TextBlockKind::Caption,
            content: vec![
                Inline::Break,
                text("A leaf."),
                Inline::Break,
                Inline::Break,
                text("A longer authored line."),
                Inline::Break,
            ],
            style: BlockStyle::default(),
            source: None,
        };
        let mut engine = LayoutEngine::new();
        for strategy in [LineBreakStrategy::Greedy, LineBreakStrategy::Optimized] {
            let mut style = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            };
            style.typesetting.line_break_strategy = strategy;
            for (width, alignment) in [(400.0, TextAlignment::Center), (90.0, TextAlignment::Start)]
            {
                let (prepared, resolved) = engine
                    .shape_figure_caption(&source, &caption, &style, width, true, false)
                    .unwrap();
                assert_eq!(resolved.style.align, alignment);
                assert_eq!(
                    prepared.text.as_ref(),
                    "\nA leaf.\n\nA longer authored line.\n"
                );
                assert_eq!(prepared.lines.start, 1);
                assert!(prepared.layout.get(2).unwrap().text_range().len() <= 1);
                assert!(content_visible_lines(&prepared).all(|index| {
                    let offset = prepared.layout.get(index).unwrap().metrics().offset;
                    if alignment == TextAlignment::Center {
                        offset > 0.0
                    } else {
                        offset.abs() < 0.01
                    }
                }));
            }
        }
    }

    #[test]
    fn image_moved_to_the_next_page_starts_at_the_page_margin() {
        let image_href = PublicationUrl::parse("images/figure.png").unwrap();
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("image-page-break-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(rebook_publication::TextRun {
                        text: "Text before a figure that must move.".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: rebook_publication::BlockStyle {
                        margin_after: 0.0,
                        ..rebook_publication::BlockStyle::default()
                    },
                    source: None,
                }),
                Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: image_href,
                    alt: "Figure".into(),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                }),
            ],
            anchors: Vec::new(),
        };
        let viewport = LayoutViewport::new(400, 140).unwrap();
        let style = ReaderStyle::default();
        let page_top = resolve_page_geometry(400.0, 140.0, &style).top;

        let layout = LayoutEngine::new()
            .layout_section(&source, &section, viewport, &style)
            .unwrap();
        let PageItem::Image(image) = &layout.pages[1].items[0] else {
            panic!("expected the image on the next page");
        };

        assert!((image.y - page_top).abs() < 0.001);
        assert!((layout.pages[1].leading_gap - IMAGE_BLOCK_GAP).abs() < 0.001);
    }

    #[test]
    fn image_keeps_its_gap_when_previous_block_spacing_already_advanced_the_page() {
        let image_href = PublicationUrl::parse("images/figure.png").unwrap();
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("image-pre-advanced-page-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(rebook_publication::TextRun {
                        text: "Text before a figure.".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: rebook_publication::BlockStyle {
                        margin_after: 300.0,
                        ..rebook_publication::BlockStyle::default()
                    },
                    source: None,
                }),
                Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: image_href,
                    alt: "Figure".into(),
                    style: ImageStyle::default(),
                    source: None,
                    text_layer: None,
                }),
            ],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 300).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();

        assert!(matches!(layout.pages[1].items[0], PageItem::Image(_)));
        assert!((layout.pages[1].leading_gap - IMAGE_BLOCK_GAP).abs() < 0.001);
    }

    #[test]
    fn oversized_figure_restores_its_outer_gap_after_moving_to_the_next_page() {
        let viewport = LayoutViewport::new(400, 300).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 260.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_separator();
        paginator.add_spacing(180.0);

        let outer_gap = 20.0;
        paginator.prepare_group(300.0, outer_gap);
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 100,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            0.0,
        );

        let pages = paginator.finish();
        assert_eq!(pages.len(), 2);
        assert!((pages[1].leading_gap - outer_gap).abs() < 0.001);
    }

    #[test]
    fn semantic_spacing_that_crosses_a_page_is_restored_in_continuous_layout() {
        let viewport = LayoutViewport::new(400, 300).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 260.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 210,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            0.0,
        );

        let semantic_gap = 20.0;
        paginator.add_semantic_spacing(semantic_gap);
        paginator.push_separator();

        let pages = paginator.finish();
        assert_eq!(pages.len(), 2);
        assert!((pages[1].leading_gap - semantic_gap).abs() < 0.001);
    }

    #[test]
    fn authored_spacing_that_crosses_a_page_is_restored_in_continuous_layout() {
        let viewport = LayoutViewport::new(400, 300).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 260.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 210,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            0.0,
        );

        paginator.add_preserved_spacing(15.0);
        paginator.add_preserved_spacing(5.0);
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 100,
                height: 50,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            0.0,
        );

        let pages = paginator.finish();
        assert_eq!(pages.len(), 2);
        assert!((pages[1].leading_gap - 20.0).abs() < 0.001);
    }

    #[test]
    fn trailing_block_spacing_survives_a_later_fit_page_break() {
        let viewport = LayoutViewport::new(400, 300).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 260.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            false,
            0.0,
        );
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 210,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            10.0,
        );
        paginator.push_image_with_gaps(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 100,
                height: 100,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
            0.0,
            0.0,
        );

        let pages = paginator.finish();
        assert_eq!(pages.len(), 2);
        assert!((pages[1].leading_gap - 10.0).abs() < 0.001);
    }

    #[test]
    fn fixed_page_image_is_vertically_centered_in_the_content_area() {
        let viewport = LayoutViewport::new(400, 500).unwrap();
        let mut paginator = Paginator::new(
            viewport,
            Rgba::BLACK,
            PageGeometry {
                left: 20.0,
                top: 40.0,
                width: 360.0,
                bottom: 460.0,
                visible_pages: 1,
                continuation_offset_x: 0.0,
            },
            true,
            0.0,
        );
        paginator.push_image(
            RasterImage {
                deferred: None,
                origin: None,
                blob: None,
                width: 200,
                height: 100,
                pixels: Vec::new().into(),
            },
            ImageStyle::default(),
            None,
            None,
        );

        let pages = paginator.finish();
        let PageItem::Image(image) = &pages[0].items[0] else {
            panic!("expected an image placement");
        };
        assert!((image.y - 200.0).abs() < 0.001);
    }

    #[test]
    fn fixed_page_replacement_stays_on_the_original_page_image() {
        let href = PublicationUrl::parse("page-1.png").unwrap();
        let spine = SpineItemId::new("pdf-page-1").unwrap();
        let source_range = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "pdf-page-text".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "pdf-page-text".into(),
                text_offset: 4,
            },
        };
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("fixed-page-translation").unwrap(),
                metadata: Metadata {
                    layout: RenditionLayout::PrePaginated,
                    ..Metadata::default()
                },
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let replacement_rect = FixedPageTextRect {
            x: 20.0,
            y: 10.0,
            width: 100.0,
            height: 40.0,
        };
        let section = Section {
            id: SpineItemId::new("pdf-page-1").unwrap(),
            href: PublicationUrl::parse("page-1.pdf").unwrap(),
            blocks: vec![Block::Image(ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                href,
                alt: "PDF page 1".into(),
                style: ImageStyle::default(),
                source: Some(source_range),
                text_layer: Some(FixedPageTextLayer {
                    width: 200.0,
                    height: 100.0,
                    text: "PDF text".into(),
                    spans: vec![FixedPageTextSpan {
                        char_range: 0..8,
                        rect: replacement_rect,
                    }],
                    replacement: Some(FixedPageTextReplacement {
                        segments: vec![FixedPageTextReplacementSegment {
                            text: "译文".into(),
                            rect: replacement_rect,
                            source_offset: 0,
                        }],
                    }),
                }),
            })],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();

        assert_eq!(layout.pages.len(), 1);
        let [PageItem::Image(image)] = layout.pages[0].items.as_slice() else {
            panic!("translation must remain attached to the fixed page image");
        };
        let replacement = image
            .replacement
            .as_ref()
            .expect("fixed page should retain its replacement overlay");
        let [segment] = replacement.segments.as_slice() else {
            panic!("expected one translated fixed-page segment");
        };
        assert!(segment.rect.x >= image.x);
        assert!(segment.rect.y >= image.y);
        assert!(segment.rect.x + segment.rect.width <= image.x + image.width);
        assert!(segment.rect.y + segment.rect.height <= image.y + image.height);
        assert_eq!(segment.text.text.as_ref(), "译文");
        assert!(segment.full_text.is_none());
        let mut section = section;
        let Block::Image(input) = &mut section.blocks[0] else {
            unreachable!()
        };
        let long = "A long translated paragraph ".repeat(120);
        input
            .text_layer
            .as_mut()
            .unwrap()
            .replacement
            .as_mut()
            .unwrap()
            .segments[0]
            .text = long.clone();
        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let PageItem::Image(img) = &layout.pages[0].items[0] else {
            unreachable!()
        };
        let segment = &img.replacement.as_ref().unwrap().segments[0];
        assert!(segment.text.text.ends_with('…'));
        assert_eq!(segment.full_text.as_deref(), Some(long.as_str()));
        assert!(segment.text.layout.height() <= segment.rect.height);
    }

    #[test]
    fn reflowable_standalone_cover_is_vertically_centered() {
        let cover = PublicationUrl::parse("images/cover.jpg").unwrap();
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("cover-test").unwrap(),
                metadata: Metadata::default(),
                cover: Some(cover.clone()),
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("cover").unwrap(),
            href: PublicationUrl::parse("cover.xhtml").unwrap(),
            blocks: vec![Block::Image(ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                href: cover,
                alt: "Cover".into(),
                style: ImageStyle::default(),
                source: None,
                text_layer: None,
            })],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let PageItem::Image(image) = &layout.pages[0].items[0] else {
            panic!("expected a cover image placement");
        };

        let style = ReaderStyle::default();
        let geometry = resolve_page_geometry(400.0, 500.0, &style);
        let expected_y = geometry.top + (geometry.bottom - geometry.top - image.height) / 2.0;
        assert!((image.y - expected_y).abs() < 0.001);
    }

    #[test]
    fn reflowable_standalone_non_cover_image_stays_in_normal_flow() {
        let image_href = PublicationUrl::parse("images/illustration.jpg").unwrap();
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("illustration-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let section = Section {
            id: SpineItemId::new("illustration").unwrap(),
            href: PublicationUrl::parse("illustration.xhtml").unwrap(),
            blocks: vec![Block::Image(ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                href: image_href,
                alt: "Illustration".into(),
                style: ImageStyle::default(),
                source: None,
                text_layer: None,
            })],
            anchors: Vec::new(),
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(400, 500).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        let PageItem::Image(image) = &layout.pages[0].items[0] else {
            panic!("expected an illustration image placement");
        };

        assert!((image.y - ReaderStyle::default().top_margin).abs() < 0.001);
    }

    #[test]
    fn quote_body_and_attribution_load_inline_symbol_images() {
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("quote-images").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let text = |kind| TextBlock {
            kind,
            content: vec![
                Inline::Text(TextRun {
                    text: "Before ".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
                Inline::Image(Box::new(rebook_publication::InlineImageRun {
                    image: ImageBlock {
                        decoration: None,
                        ocr_text: None,
                        formula_image: false,
                        formula: None,
                        href: PublicationUrl::parse("symbol.png").unwrap(),
                        alt: String::new(),
                        style: ImageStyle::default(),
                        source: None,
                        text_layer: None,
                    },
                    size_scale: 1.0,
                    intrinsic_sizing: false,
                    vertical_align: InlineImageAlignment::Middle,
                    presentation: true,
                })),
                Inline::Text(TextRun {
                    text: " after".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
            ],
            style: BlockStyle::default(),
            source: None,
        };
        let section = Section {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Quote(QuoteBlock {
                body: vec![text(TextBlockKind::Blockquote)],
                attribution: Some(text(TextBlockKind::QuoteAttribution)),
                source: None,
            })],
            anchors: Vec::new(),
        };
        for typesetting in [ReaderTypesetting::default(), ReaderTypesetting::unified()] {
            let layout = LayoutEngine::new()
                .layout_section(
                    &source,
                    &section,
                    LayoutViewport::new(600, 600).unwrap(),
                    &ReaderStyle {
                        typesetting,
                        ..Default::default()
                    },
                )
                .unwrap();
            let texts = layout
                .pages
                .iter()
                .flat_map(|page| &page.items)
                .filter_map(|item| {
                    if let PageItem::Text(text) = item {
                        Some(text)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(texts.len(), 2);
            for text in texts {
                assert_eq!(text.inline_images.len(), 1);
                assert!(text.text.contains("Before") && text.text.contains("after"));
            }
        }
    }

    #[test]
    fn unified_quote_is_one_padded_card_with_right_aligned_attribution() {
        let spine = SpineItemId::new("chapter").unwrap();
        let range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: length,
            },
        };
        let text = |kind, value: &str, source| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: Some(source),
        };
        let body_range = range("quote-body", 18);
        let attribution_range = range("quote-source", 12);
        let quote_range = SourceRange {
            start: body_range.start.clone(),
            end: attribution_range.end.clone(),
        };
        let section = Section {
            id: spine.clone(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Quote(QuoteBlock {
                body: vec![text(
                    TextBlockKind::Blockquote,
                    "A structural quote.",
                    body_range,
                )],
                attribution: Some(text(
                    TextBlockKind::QuoteAttribution,
                    "The source",
                    attribution_range,
                )),
                source: Some(quote_range),
            })],
            anchors: Vec::new(),
        };
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("quote-layout-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(420, 360).unwrap(),
                &style,
            )
            .unwrap();
        let page = &layout.pages[0];
        let quote = page
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Quote(quote) => Some(quote),
                _ => None,
            })
            .expect("quote card should be positioned");
        let texts = page
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(texts.len(), 2);
        assert_eq!(quote.sources.len(), 2);
        let expected_quote_padding = style.typography.font_size
            * paragraph_indent_em(&style.typesetting, style.writing_system);
        assert!(texts[0].origin_x >= quote.x + expected_quote_padding);
        assert!(quote.height > QUOTE_VERTICAL_PADDING * 2.0);
        assert!(
            texts[1]
                .layout
                .get(0)
                .is_some_and(|line| line.metrics().offset > 0.0),
            "attribution should align to the inline end"
        );

        let solo_range = range("quote-without-source", 26);
        let solo_section = Section {
            id: spine.clone(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![Block::Quote(QuoteBlock {
                body: vec![text(
                    TextBlockKind::Blockquote,
                    "A quotation without a source.",
                    solo_range.clone(),
                )],
                attribution: None,
                source: Some(solo_range),
            })],
            anchors: Vec::new(),
        };
        let solo_layout = LayoutEngine::new()
            .layout_section(
                &source,
                &solo_section,
                LayoutViewport::new(420, 360).unwrap(),
                &style,
            )
            .unwrap();
        let solo_page = &solo_layout.pages[0];
        let solo_quote = solo_page
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Quote(quote) => Some(quote),
                _ => None,
            })
            .expect("source-free quote card should be positioned");
        let solo_text = solo_page
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Text(text) => Some(text),
                _ => None,
            })
            .expect("source-free quote body should be positioned");
        let last_line = solo_text
            .lines
            .end
            .checked_sub(1)
            .and_then(|index| solo_text.layout.get(index))
            .expect("source-free quote should have a visible line");
        let metrics = last_line.metrics();
        let text_bottom = solo_text.origin_y
            + metrics
                .block_max_coord
                .max(metrics.block_min_coord + metrics.line_height);
        let bottom_padding = solo_quote.y + solo_quote.height - text_bottom;
        assert!(
            (bottom_padding - QUOTE_VERTICAL_PADDING).abs() < 0.01,
            "source-free quote should have one bottom padding, got {bottom_padding}"
        );

        let before_range = range("before-quote", 13);
        let balanced_quote_range = range("balanced-quote", 17);
        let after_range = range("after-quote", 12);
        let balanced_section = Section {
            id: solo_section.id.clone(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(text(
                    TextBlockKind::Paragraph,
                    "Before quote.",
                    before_range,
                )),
                Block::Quote(QuoteBlock {
                    body: vec![text(
                        TextBlockKind::Blockquote,
                        "Balanced quotation.",
                        balanced_quote_range.clone(),
                    )],
                    attribution: None,
                    source: Some(balanced_quote_range),
                }),
                Block::Text(text(TextBlockKind::Paragraph, "After quote.", after_range)),
            ],
            anchors: Vec::new(),
        };
        let balanced_layout = LayoutEngine::new()
            .layout_section(
                &source,
                &balanced_section,
                LayoutViewport::new(420, 360).unwrap(),
                &style,
            )
            .unwrap();
        let balanced_page = &balanced_layout.pages[0];
        let balanced_quote = balanced_page
            .items
            .iter()
            .find_map(|item| match item {
                PageItem::Quote(quote) => Some(quote),
                _ => None,
            })
            .expect("balanced quote card should be positioned");
        let balanced_texts = balanced_page
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(balanced_texts.len(), 3);
        let text_top = |text: &TextPlacement| {
            let first = text
                .layout
                .get(text.lines.start)
                .expect("text placement should have a first line");
            text.origin_y + first.metrics().block_min_coord
        };
        let text_bottom = |text: &TextPlacement| {
            let last = text
                .lines
                .end
                .checked_sub(1)
                .and_then(|index| text.layout.get(index))
                .expect("text placement should have a last line");
            let metrics = last.metrics();
            text.origin_y
                + metrics
                    .block_max_coord
                    .max(metrics.block_min_coord + metrics.line_height)
        };
        let margin_before = balanced_quote.y - text_bottom(balanced_texts[0]);
        let margin_after = text_top(balanced_texts[2]) - (balanced_quote.y + balanced_quote.height);
        assert!(
            (margin_before - margin_after).abs() < 0.01,
            "quote margins should be symmetric, got {margin_before} before and {margin_after} after"
        );
    }

    #[test]
    fn unified_short_quote_keeps_its_attribution_on_the_same_page() {
        let spine = SpineItemId::new("chapter").unwrap();
        let range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: length,
            },
        };
        let text = |kind, value: &str, source| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: Some(source),
        };
        // Nine quote-owned rules leave enough room for the quote body but not its
        // attribution. The complete short quote should move as one unit.
        let mut blocks = vec![Block::Separator(SeparatorBlock::rule_in_quote()); 9];
        blocks.push(Block::Quote(QuoteBlock {
            body: vec![text(
                TextBlockKind::Blockquote,
                "Reading entails intense mental activity; thoughtful readers pause and reflect.",
                range("quote-body", 79),
            )],
            attribution: Some(text(
                TextBlockKind::QuoteAttribution,
                "Mortimer Adler",
                range("quote-source", 14),
            )),
            source: None,
        }));
        let section = Section {
            id: spine,
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks,
            anchors: Vec::new(),
        };
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("quote-keep-together-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        let layout = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(420, 360).unwrap(),
                &style,
            )
            .unwrap();
        let page_for = |node: &str| {
            layout.pages.iter().position(|page| {
                page.items.iter().any(|item| {
                    let PageItem::Text(text) = item else {
                        return false;
                    };
                    text.source
                        .as_ref()
                        .is_some_and(|source| source.start.node == node)
                })
            })
        };
        let body_page = page_for("quote-body").expect("quote body should be laid out");
        let source_page = page_for("quote-source").expect("quote attribution should be laid out");
        assert_eq!(body_page, source_page);
        assert!(body_page > 0, "awkward remainder should move the quote");
    }

    #[test]
    fn unified_quote_never_leaves_an_orphaned_accent_bar_at_a_page_boundary() {
        let spine = SpineItemId::new("chapter").unwrap();
        let range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: length,
            },
        };
        let text = |kind, value: String, source| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: value,
                style: TextStyle::default(),
                link: None,
            })],
            style: rebook_publication::BlockStyle::default(),
            source: Some(source),
        };
        let section = Section {
            id: spine.clone(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            blocks: vec![
                Block::Text(text(
                    TextBlockKind::Paragraph,
                    "A preceding paragraph fills the page before the quotation. ".repeat(18),
                    range("preceding", 1_026),
                )),
                Block::Quote(QuoteBlock {
                    body: vec![text(
                        TextBlockKind::Blockquote,
                        "The quotation must begin together with its accent bar.".into(),
                        range("quote-body", 55),
                    )],
                    attribution: Some(text(
                        TextBlockKind::QuoteAttribution,
                        "The source".into(),
                        range("quote-source", 10),
                    )),
                    source: None,
                }),
            ],
            anchors: Vec::new(),
        };
        let source = EmptySource {
            book: Book {
                id: PublicationId::new("quote-boundary-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..ReaderStyle::default()
        };

        for height in (220..=420).step_by(8) {
            let layout = LayoutEngine::new()
                .layout_section(
                    &source,
                    &section,
                    LayoutViewport::new(420, height).unwrap(),
                    &style,
                )
                .unwrap();
            for page in &layout.pages {
                if !page
                    .items
                    .iter()
                    .any(|item| matches!(item, PageItem::Quote(_)))
                {
                    continue;
                }
                let has_quote_text = page.items.iter().any(|item| {
                    let PageItem::Text(text) = item else {
                        return false;
                    };
                    text.source.as_ref().is_some_and(|source| {
                        matches!(source.start.node.as_str(), "quote-body" | "quote-source")
                    })
                });
                assert!(
                    has_quote_text,
                    "viewport height {height} produced a quote decoration without quote text"
                );
            }
        }
    }
    #[test]
    fn media_source_alignment_uses_media_edge_and_preserves_author_ir() {
        let source = EmptySource::new("source-alignment");
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            ..Default::default()
        };
        let mut engine = LayoutEngine::new();
        for (value, media_width, expected) in [
            ("Source: Author", 250.0, TextAlignment::End),
            (
                "Source: A longer credit to the photographer",
                40.0,
                TextAlignment::Center,
            ),
            (
                "Source: First line\nSecond line",
                250.0,
                TextAlignment::Start,
            ),
        ] {
            let block = TextBlock {
                kind: TextBlockKind::QuoteAttribution,
                content: vec![Inline::Text(TextRun {
                    text: value.into(),
                    style: TextStyle {
                        bold: true,
                        italic: true,
                        emphasis: true,
                        alternate_voice: true,
                        citation: true,
                        ..Default::default()
                    },
                    link: None,
                })],
                style: Default::default(),
                source: None,
            };
            let (prepared, resolved) = engine
                .shape_caption_with_emphasis(&source, &block, &style, 600.0, true, false, None)
                .unwrap();
            let mut captions = vec![(prepared, resolved)];
            engine
                .align_media_sources(&source, &mut captions, &style, 600.0, media_width)
                .unwrap();
            assert_eq!(captions[0].1.style.align, expected, "{value}");
            assert!(
                captions[0]
                    .1
                    .content
                    .iter()
                    .flat_map(Inline::text_runs)
                    .all(|run| !run.style.bold
                        && !run.style.italic
                        && !run.style.emphasis
                        && !run.style.alternate_voice
                        && !run.style.citation)
            );
            assert!(
                block.content[0].text_runs()[0].style.bold,
                "authored IR remains intact"
            );
            if expected == TextAlignment::End {
                assert!((captions[0].0.start_offset - 175.0).abs() < 0.1);
            }
        }
        // An ordinary quote attribution does not become a media source.
        let mut block = TextBlock {
            kind: TextBlockKind::QuoteAttribution,
            content: vec![Inline::Text(TextRun {
                text: "Author Name".into(),
                style: TextStyle {
                    emphasis: true,
                    ..Default::default()
                },
                link: None,
            })],
            style: Default::default(),
            source: None,
        };
        assert!(!is_media_source(&block));
        let (prepared, resolved) = engine
            .shape_caption_with_emphasis(&source, &block, &style, 600.0, true, false, None)
            .unwrap();
        let before = resolved.clone().into_owned();
        let mut captions = vec![(prepared, resolved)];
        engine
            .align_media_sources(&source, &mut captions, &style, 600.0, 100.0)
            .unwrap();
        assert_eq!(captions[0].1.as_ref(), &before);
        block.kind = TextBlockKind::Blockquote;
        assert!(!is_media_source(&block));
    }


}

#[cfg(test)]
mod font_reuse_tests {
    use super::*;
    #[test]
    fn svg_font_discovery_is_shared_across_sessions_and_threads() {
        let first = LayoutEngine::new();
        let second = LayoutEngine::new();
        assert!(Arc::ptr_eq(
            &first.svg_options.fontdb,
            &second.svg_options.fontdb
        ));
        let other = std::thread::spawn(|| LayoutEngine::new().svg_options.fontdb)
            .join()
            .unwrap();
        assert!(Arc::ptr_eq(&first.svg_options.fontdb, &other));
    }

}
