//! Adapter between Parley's shaped clusters and the paragraph optimizer.

use std::collections::HashMap;
use std::ops::Range;

use crate::text_layout::Layout;
use parley::{InlineBox, InlineBoxKind};
use unicode_script::{Script, UnicodeScript};

use crate::{TextBaseline, TextBrush};

use super::knuth_plass::{self, ClusterItem, LineBreak, ParagraphOptions};

mod sentences;
pub(crate) use sentences::plan_sentences;

const MIXED_SCRIPT_SPACING_EM: f32 = 0.25;
const MIXED_SCRIPT_SHRINK_EM: f32 = 0.125;

/// Reuse font fallback and shaped glyphs when only cluster advances change.
pub(crate) fn reuse_spacing(
    layout: &Layout<TextBrush>,
    text: &str,
    plan: &ParagraphPlan,
    width: f32,
) -> Option<Layout<TextBrush>> {
    let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
    let mut adjusted = layout.clone();
    apply_breaks(&mut adjusted, text, &plan.lines, width)?;
    adjusted.align(
        parley::Alignment::Start,
        parley::AlignmentOptions::default(),
    );
    adjusted.apply_spacing(&plan.adjustments)?;
    Some(adjusted)
}

/// Justify already wrapped LTR prose, including explicit subparagraph breaks.
/// Keep the selected breaks and share excess space with CJK boundaries after
/// ordinary spaces have reached 150% of their natural width.
#[cfg(test)]
pub(crate) fn plan_wrapped_justification(
    layout: &mut Layout<TextBrush>,
    text: &str,
    column_width: f32,
) -> Option<ParagraphPlan> {
    plan_wrapped_with_sentence_prefix(layout, text, column_width, None, true)
}

#[cfg(test)]
pub(crate) fn plan_wrapped_with_sentence_prefix(
    layout: &mut Layout<TextBrush>,
    text: &str,
    column_width: f32,
    reference: Option<(&Layout<TextBrush>, &str)>,
    justify_suffix: bool,
) -> Option<ParagraphPlan> {
    plan_wrapped_with_protected_prefix(layout, text, column_width, reference, justify_suffix, 0)
}

pub(crate) fn plan_wrapped_with_protected_prefix(
    layout: &mut Layout<TextBrush>,
    text: &str,
    column_width: f32,
    reference: Option<(&Layout<TextBrush>, &str)>,
    justify_suffix: bool,
    protected_prefix: usize,
) -> Option<ParagraphPlan> {
    let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
    if layout.is_rtl()
        || layout
            .inline_boxes()
            .any(|item| item.kind != InlineBoxKind::InFlow)
    {
        return None;
    }
    layout.break_all_lines(Some(column_width));
    repair_trailing_footnote_line(layout, text, column_width);
    let preserved = reference.and_then(|(original, original_text)| {
        preserve_sentence_prefix(layout, text, original, original_text, column_width)
    });
    // Prefix preservation rewraps the remaining sentences. Enforce reference
    // attachment on those final breaks as well, including translated prose.
    repair_trailing_footnote_line(layout, text, column_width);
    layout.align(
        parley::Alignment::Start,
        parley::AlignmentOptions::default(),
    );
    let mut lines = Vec::new();
    let mut adjustments = preserved
        .as_ref()
        .map_or_else(Vec::new, |(_, spacing)| spacing.clone());
    let mut breakpoint = 0;
    for line in layout.lines() {
        let mut clusters = Vec::new();
        for run in line.runs() {
            if run.is_rtl() {
                return None;
            }
            for cluster in run.clusters() {
                clusters.push((
                    cluster.text_range(),
                    cluster.advance(),
                    cluster.style().brush,
                ));
            }
        }
        // Explicit breaks use the same item counts as Parley's line breaker:
        // each in-flow formula/image is one indivisible item, too.
        let box_count = line
            .items()
            .filter(|item| matches!(item, crate::text_layout::PositionedLayoutItem::InlineBox(_)))
            .count();
        let cluster_count = u32::try_from(clusters.len() + box_count).ok()?;
        if cluster_count == 0 {
            return None;
        }
        breakpoint += cluster_count;
        let metrics = line.metrics();
        let natural_width = metrics.advance - metrics.hanging_advance;
        lines.push(LineBreak {
            cluster_count,
            breakpoint,
            natural_width,
            adjustment_ratio: 0.0,
            badness: 0.0,
            hyphenated: false,
        });
        if !justify_suffix
            || preserved
                .as_ref()
                .is_some_and(|(end, _)| line.text_range().start <= *end)
            || matches!(
                line.break_reason(),
                parley::layout::BreakReason::None | parley::layout::BreakReason::Explicit
            )
        {
            continue;
        }
        let extra = (column_width - metrics.offset - natural_width).max(0.0);
        let end = clusters
            .iter()
            .rposition(|(range, _, _)| !text[range.clone()].chars().all(is_reference_suffix))
            .map_or(0, |index| index + 1);
        let mut slots = Vec::new();
        for (index, (range, advance, brush)) in clusters[..end].iter().enumerate() {
            let source = &text[range.clone()];
            let space = matches!(source, " " | "\u{00a0}" | "\u{3000}");
            let cjk = index + 1 < end
                && !layout.inline_boxes().any(|item| {
                    item.index >= range.end && item.index <= clusters[index + 1].0.start
                })
                && source.chars().last().is_some_and(is_cjk_justification_char)
                && text[clusters[index + 1].0.clone()]
                    .chars()
                    .next()
                    .is_some_and(is_cjk_justification_char)
                && !brush.footnote_reference
                && !clusters[index + 1].2.footnote_reference;
            if range.start >= protected_prefix && (space || cjk) {
                slots.push((range.clone(), if space { advance * 0.5 } else { 0.0 }));
            }
        }
        let capacity: f32 = slots.iter().map(|(_, capacity)| capacity).sum();
        let ratio = if capacity > 0.0 {
            (extra / capacity).min(1.0)
        } else {
            0.0
        };
        let remainder = if slots.is_empty() {
            0.0
        } else {
            (extra - capacity).max(0.0) / slots.iter().map(|_| 1.0_f32).sum::<f32>()
        };
        for (range, capacity) in slots {
            let amount = capacity * ratio + remainder;
            if amount > f32::EPSILON {
                adjustments.push(SpacingAdjustment { range, amount });
            }
        }
    }
    Some(ParagraphPlan {
        hyphen_offsets: vec![None; lines.len()],
        lines,
        adjustments,
    })
}

fn preserve_sentence_prefix(
    layout: &mut Layout<TextBrush>,
    text: &str,
    original: &Layout<TextBrush>,
    original_text: &str,
    width: f32,
) -> Option<(usize, Vec<SpacingAdjustment>)> {
    let end = text.find('\n')?;
    if end == 0
        || original.is_rtl()
        || original.inline_boxes().next().is_some()
        || original_text.get(..end)? != &text[..end]
    {
        return None;
    }
    let mut original_clusters = Vec::new();
    let mut line_counts = Vec::new();
    for line in original.lines() {
        let mut count = 0_u32;
        for run in line.runs() {
            if run.is_rtl() {
                return None;
            }
            for cluster in run.clusters() {
                let range = cluster.text_range();
                if range.start >= end {
                    continue;
                }
                if range.end > end {
                    return None;
                }
                count += u32::try_from(text[range.clone()].chars().count()).ok()?;
                original_clusters.push((range, cluster.advance()));
            }
        }
        if count > 0 {
            line_counts.push(count);
        }
        if line.text_range().end >= end {
            break;
        }
    }
    let mut natural = Vec::new();
    let mut found_break = false;
    for line in layout.lines() {
        for run in line.runs() {
            if run.is_rtl() {
                return None;
            }
            for cluster in run.clusters() {
                let range = cluster.text_range();
                if range.start < end {
                    natural.push((range, cluster.advance()));
                } else if range == (end..end + 1) {
                    found_break = true;
                }
            }
        }
    }
    if !found_break || original_clusters.len() != natural.len() {
        return None;
    }
    let mut spacing = Vec::new();
    for ((range, desired), (actual_range, advance)) in original_clusters.into_iter().zip(natural) {
        if range != actual_range {
            return None;
        }
        let amount = desired - advance;
        if amount.abs() > 0.0001 {
            spacing.push(SpacingAdjustment { range, amount });
        }
    }
    *line_counts.last_mut()? += 1; // Consume the inserted newline, retaining its sentence indent.
    let mut breaker = layout.break_lines();
    for count in line_counts {
        breaker.break_next_with_length(count)?;
        breaker.set_prior_line_width(width);
    }
    breaker.break_remaining(width);
    Some((end, spacing))
}

/// A spacing delta applied to every shaped cluster in this byte range.
#[derive(Clone, Debug, PartialEq)]
pub struct SpacingAdjustment {
    pub range: Range<usize>,
    pub amount: f32,
}

/// Breakpoints and range styles needed to reproduce an optimized paragraph.
#[derive(Clone, Debug, PartialEq)]
pub struct ParagraphPlan {
    pub lines: Vec<LineBreak>,
    pub adjustments: Vec<SpacingAdjustment>,
    pub hyphen_offsets: Vec<Option<usize>>,
}

/// One renderer-shaped text cluster supplied to the shared paragraph optimizer.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredCluster {
    pub range: Range<usize>,
    pub advance: f32,
    pub em: f32,
    pub ordinary_baseline: bool,
    pub footnote_reference: bool,
}

/// Reads exact shaped-cluster metrics, maps ICU4X UAX #14 boundaries onto
/// them, and computes both line breaks and cluster spacing for a paragraph.
#[cfg(test)]
pub(crate) fn plan_optimized(
    layout: &mut Layout<TextBrush>,
    text: &str,
    column_width: f32,
    first_line_indent: f32,
    default_em: f32,
    hyphen_breaks: &HashMap<usize, f32>,
) -> Option<ParagraphPlan> {
    plan_optimized_with_hanging_indent(
        layout,
        text,
        column_width,
        first_line_indent,
        0.0,
        default_em,
        hyphen_breaks,
    )
}

#[cfg(test)]
pub(crate) fn plan_optimized_with_hanging_indent(
    layout: &mut Layout<TextBrush>,
    text: &str,
    column_width: f32,
    first_line_indent: f32,
    continuation_indent: f32,
    default_em: f32,
    hyphen_breaks: &HashMap<usize, f32>,
) -> Option<ParagraphPlan> {
    let analysis = ParagraphAnalysis::new(text);
    plan_optimized_reusable(layout, text, column_width, first_line_indent, continuation_indent,
        default_em, hyphen_breaks, &analysis).map(|prepared| prepared.plan)
}

/// Immutable text analysis shared by the bounded hyphen-fence refinement loop.
pub(crate) struct ParagraphAnalysis {
    supported: bool,
    legal_breaks: Vec<usize>,
    protected_prefix: usize,
}

impl ParagraphAnalysis {
    pub(crate) fn new(text: &str) -> Self {
        let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
        let supported = is_supported_ltr_prose(text);
        Self { supported, legal_breaks: if supported { super::engine::legal_breaks(text) } else { Vec::new() }, protected_prefix: 0 }
    }

    pub(crate) fn with_protected_prefix(mut self, prefix: usize) -> Self {
        self.protected_prefix = prefix;
        self
    }
}

pub(crate) struct ReusableParagraphPlan {
    pub(crate) plan: ParagraphPlan,
    clusters: Vec<MeasuredCluster>,
    explicit: bool,
}

impl ReusableParagraphPlan {
    /// A shaping fence may change glyphs without changing any optimizer input.
    /// Exact metrics equality permits the existing optimum to be reused. Any
    /// cluster, fallback size or reference attachment change triggers re-planning.
    pub(crate) fn matches(&self, layout: &mut Layout<TextBrush>) -> bool {
        let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
        measured_prose_clusters(layout, self.explicit).is_some_and(|clusters| clusters == self.clusters)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_optimized_reusable(
    layout: &mut Layout<TextBrush>, text: &str, column_width: f32,
    first_line_indent: f32, continuation_indent: f32, default_em: f32,
    hyphen_breaks: &HashMap<usize, f32>, analysis: &ParagraphAnalysis,
) -> Option<ReusableParagraphPlan> {
    let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
    let has_in_flow_box = layout
        .inline_boxes()
        .any(|inline_box| inline_box.kind == InlineBoxKind::InFlow);
    if (text.is_empty() && !has_in_flow_box)
        || !column_width.is_finite()
        || column_width <= 0.0
        || !default_em.is_finite()
        || default_em <= 0.0
        || !analysis.supported
        || layout.is_rtl()
    {
        return None;
    }

    let clusters = measured_clusters(layout)?;
    let plan = plan_measured_content_with_analysis(text, &clusters,
        &layout.inline_boxes().collect::<Vec<_>>(), column_width, first_line_indent,
        continuation_indent, default_em, hyphen_breaks, analysis)?;
    Some(ReusableParagraphPlan { plan, clusters, explicit: false })
}

fn measured_clusters(layout: &mut Layout<TextBrush>) -> Option<Vec<MeasuredCluster>> {
    measured_prose_clusters(layout, false)
}
fn measured_prose_clusters(layout: &mut Layout<TextBrush>, explicit: bool) -> Option<Vec<MeasuredCluster>> {
    layout.break_all_lines(None);
    if !explicit && layout.len() != 1 {
        return None;
    }
    let mut clusters = Vec::new();
    for line in layout.lines() {
    for run in line.runs() {
        let em = run.font_size();
        for cluster in run.clusters() {
            if !explicit && cluster.is_hard_line_break() {
                return None;
            }
            let range = cluster.text_range();
            let brush = cluster.style().brush;
            clusters.push(MeasuredCluster {
                range,
                advance: cluster.advance(),
                em,
                ordinary_baseline: brush.baseline == TextBaseline::Normal,
                footnote_reference: brush.footnote_reference,
            });
        }
    }
    }
    clusters.sort_by_key(|c| c.range.start);

    Some(clusters)
}

/// Applies the same Unicode-aware Knuth--Plass paragraph optimization used by
/// the reader to clusters measured by another renderer.
#[must_use]
pub fn plan_measured_text(
    text: &str,
    measured: &[MeasuredCluster],
    column_width: f32,
    first_line_indent: f32,
    default_em: f32,
) -> Option<ParagraphPlan> {
    plan_measured_content(
        text,
        measured,
        &[],
        column_width,
        first_line_indent,
        0.0,
        default_em,
        &HashMap::new(),
    )
}

#[allow(clippy::too_many_lines)]
fn plan_measured_content(
    text: &str,
    measured: &[MeasuredCluster],
    inline_boxes: &[InlineBox],
    column_width: f32,
    first_line_indent: f32,
    continuation_indent: f32,
    default_em: f32,
    hyphen_breaks: &HashMap<usize, f32>,
) -> Option<ParagraphPlan> {
    let analysis = ParagraphAnalysis::new(text);
    plan_measured_content_with_analysis(text, measured, inline_boxes, column_width,
        first_line_indent, continuation_indent, default_em, hyphen_breaks, &analysis)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn plan_measured_content_with_analysis(
    text: &str, measured: &[MeasuredCluster], inline_boxes: &[InlineBox],
    column_width: f32, first_line_indent: f32, continuation_indent: f32,
    default_em: f32, hyphen_breaks: &HashMap<usize, f32>, analysis: &ParagraphAnalysis,
) -> Option<ParagraphPlan> {
    let mut in_flow_boxes = inline_boxes
        .iter()
        .filter(|inline_box| inline_box.kind == InlineBoxKind::InFlow)
        .collect::<Vec<_>>();
    in_flow_boxes.sort_by_key(|inline_box| inline_box.index);
    if (text.is_empty() && in_flow_boxes.is_empty())
        || (measured.is_empty() && in_flow_boxes.is_empty())
        || !column_width.is_finite()
        || column_width <= 0.0
        || !default_em.is_finite()
        || default_em <= 0.0
        || !analysis.supported
    {
        return None;
    }
    let legal_breaks = &analysis.legal_breaks;
    let mut expected_start = 0;
    let mut text_clusters = Vec::with_capacity(measured.len());
    for cluster in measured {
        if cluster.range.start != expected_start || cluster.range.end <= cluster.range.start {
            return None;
        }
        let source = text.get(cluster.range.clone())?;
        let mut characters = source.chars();
        let first = characters.next()?;
        let last = characters.last().unwrap_or(first);
        let ordinary_break = legal_breaks.binary_search(&cluster.range.end).is_ok();
        text_clusters.push(ShapedCluster {
            range: cluster.range.clone(),
            advance: cluster.advance,
            em: cluster.em,
            first,
            last,
            is_space: cluster.range.start >= analysis.protected_prefix
                && source.chars().all(|character| character.is_whitespace()),
            is_breakable_space: cluster.range.start >= analysis.protected_prefix
                && source.chars().all(is_breakable_space),
            break_after: ordinary_break || hyphen_breaks.contains_key(&cluster.range.end),
            ordinary_baseline: cluster.ordinary_baseline,
            footnote_reference: cluster.footnote_reference,
            inline_box: false,
            hyphen_width_after: if ordinary_break {
                0.0
            } else {
                hyphen_breaks
                    .get(&cluster.range.end)
                    .copied()
                    .unwrap_or(0.0)
            },
        });
        expected_start = cluster.range.end;
    }
    if expected_start != text.len() {
        return None;
    }

    let mut clusters = Vec::with_capacity(text_clusters.len() + in_flow_boxes.len());
    let mut text_clusters = text_clusters.into_iter().peekable();
    for inline_box in in_flow_boxes {
        if inline_box.index > text.len()
            || !text.is_char_boundary(inline_box.index)
            || !inline_box.width.is_finite()
            || inline_box.width < 0.0
        {
            return None;
        }
        while text_clusters
            .peek()
            .is_some_and(|cluster| cluster.range.end <= inline_box.index)
        {
            clusters.push(text_clusters.next()?);
        }
        clusters.push(ShapedCluster {
            range: inline_box.index..inline_box.index,
            advance: inline_box.width,
            em: default_em,
            first: '\u{fffc}',
            last: '\u{fffc}',
            is_space: false,
            is_breakable_space: false,
            break_after: legal_breaks.binary_search(&inline_box.index).is_ok(),
            ordinary_baseline: false,
            footnote_reference: false,
            inline_box: true,
            hyphen_width_after: 0.0,
        });
    }
    clusters.extend(text_clusters);
    keep_footnotes_with_anchor(&mut clusters);
    clusters.last_mut()?.break_after = true;

    let items = shaped_cluster_items(&clusters)?;
    let cluster_total = u32::try_from(clusters.len()).ok()?;
    let mut options = ParagraphOptions::new(column_width, default_em);
    options.first_line_indent = first_line_indent.max(0.0);
    options.continuation_indent = continuation_indent.max(0.0);
    let optimized = knuth_plass::optimize_clusters(&items, options)?;
    if optimized
        .lines
        .iter()
        .map(|line| line.cluster_count)
        .sum::<u32>()
        != cluster_total
    {
        return None;
    }
    let adjustments = merge_spacing_adjustments(&clusters, &optimized.adjustments);
    let hyphen_offsets = optimized
        .lines
        .iter()
        .map(|line| {
            if !line.hyphenated {
                return Some(None);
            }
            let index = usize::try_from(line.breakpoint).ok()?.checked_sub(1)?;
            Some(Some(clusters.get(index)?.range.end))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ParagraphPlan {
        lines: optimized.lines,
        adjustments,
        hyphen_offsets,
    })
}

/// Forces a rebuilt layout to use the selected cluster counts.
pub(crate) fn apply_breaks(
    layout: &mut Layout<TextBrush>,
    text: &str,
    lines: &[LineBreak],
    column_width: f32,
) -> Option<()> {
    let _timing = crate::timing::stage(crate::timing::TimingStage::LineBreak);
    if lines.is_empty() || !column_width.is_finite() || column_width <= 0.0 {
        return None;
    }
    layout.break_all_lines(None);
    let counts = item_character_counts(layout, text)?;
    let mut offset = 0;
    let mut breaker = layout.break_lines();
    for line in lines {
        let end = offset + usize::try_from(line.cluster_count).ok()?;
        let count = counts
            .get(offset..end)?
            .iter()
            .try_fold(0_u32, |total, count| total.checked_add(*count))?;
        breaker.break_next_with_length(count)?;
        breaker.set_prior_line_width(column_width);
        offset = end;
    }
    breaker.finish();
    if layout.len() != lines.len() {
        return None;
    }
    for line in layout.lines().skip(1) {
        if line
            .runs()
            .find_map(|run| {
                run.clusters()
                    .next()
                    .map(|cluster| cluster.is_ligature_continuation())
            })
            .unwrap_or(false)
        {
            return None;
        }
    }
    Some(())
}

fn item_character_counts(layout: &Layout<TextBrush>, text: &str) -> Option<Vec<u32>> {
    let mut boxes = layout
        .inline_boxes()
        .filter(|b| b.kind == InlineBoxKind::InFlow)
        .peekable();
    let mut counts = Vec::new();
    for line in layout.lines() {
        for run in line.runs() {
            for cluster in run.clusters() {
                let range = cluster.text_range();
                while boxes.peek().is_some_and(|b| b.index <= range.start) {
                    boxes.next();
                    counts.push(1);
                }
                counts.push(u32::try_from(text.get(range)?.chars().count()).ok()?);
            }
        }
    }
    counts.extend(boxes.map(|_| 1));
    Some(counts)
}

#[cfg(test)]
pub(crate) fn positioned_line_content_end(line: crate::text_layout::Line<'_, TextBrush>) -> f32 {
    let mut glyph_end = 0.0_f32;
    let mut inline_end = 0.0_f32;
    for item in line.items() {
        match item {
            crate::text_layout::PositionedLayoutItem::GlyphRun(glyph_run) => {
                glyph_end = glyph_end.max(glyph_run.offset() + glyph_run.advance());
            }
            crate::text_layout::PositionedLayoutItem::InlineBox(inline_box) => {
                inline_end = inline_end.max(inline_box.x + inline_box.width);
            }
        }
    }
    (glyph_end - line.metrics().hanging_advance)
        .max(inline_end)
        .max(0.0)
}

#[derive(Clone, Debug)]
#[allow(clippy::struct_excessive_bools)]
struct ShapedCluster {
    range: Range<usize>,
    advance: f32,
    em: f32,
    first: char,
    last: char,
    is_space: bool,
    is_breakable_space: bool,
    break_after: bool,
    ordinary_baseline: bool,
    footnote_reference: bool,
    inline_box: bool,
    hyphen_width_after: f32,
}

// Closing punctuation and invisible separators are not prose anchors.
fn is_reference_suffix(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '\u{2060}'
                | '\u{200b}'
                | '.'
                | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | ')'
                | ']'
                | '}'
                | '\''
                | '"'
                | '\u{2026}'
        )
        || is_closing_punctuation(character, true)
}

fn keep_footnotes_with_anchor(clusters: &mut [ShapedCluster]) {
    for index in 1..clusters.len() {
        if !clusters[index].footnote_reference {
            continue;
        }
        let mut previous = index - 1;
        loop {
            if matches!(clusters[previous].last, '\n' | '\r') {
                break;
            }
            clusters[previous].break_after = false;
            clusters[previous].hyphen_width_after = 0.0;
            if previous == 0
                || !(clusters[previous].footnote_reference
                    || is_reference_suffix(clusters[previous].last))
            {
                break;
            }
            previous -= 1;
        }
        // Keep a following closing-punctuation chain with the marker as well.
        let mut next = index + 1;
        while next < clusters.len()
            && !matches!(clusters[next].first, '\n' | '\r')
            && (clusters[next].footnote_reference || is_reference_suffix(clusters[next].first))
        {
            clusters[next - 1].break_after = false;
            clusters[next - 1].hyphen_width_after = 0.0;
            next += 1;
        }
    }
}

/// Native wrapping is also used when optimization is unavailable. Repair the
/// trailing icon-only line without changing text, source offsets, or hard breaks.
pub(crate) fn repair_trailing_footnote_line(
    layout: &mut Layout<TextBrush>,
    text: &str,
    width: f32,
) {
    if layout.is_rtl()
        || layout.inline_boxes().next().is_some()
        || text.contains('\t')
        || layout.len() < 2
    {
        return;
    }
    if !layout.lines().any(|line| {
        line.runs().any(|run| {
            run.clusters()
                .any(|cluster| cluster.style().brush.footnote_reference)
        })
    }) {
        return;
    }
    let lines = layout.lines().collect::<Vec<_>>();
    let clusters = lines
        .iter()
        .map(|line| {
            line.runs()
                .flat_map(|run| {
                    run.clusters()
                        .map(|cluster| {
                            (
                                cluster.text_range(),
                                cluster.advance(),
                                cluster.style().brush.footnote_reference,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut counts = clusters.iter().map(Vec::len).collect::<Vec<_>>();
    let mut changed = false;
    let legal = super::engine::legal_breaks(text);
    for last in 1..clusters.len() {
        // Repair every sentence's soft-wrapped tail, without crossing a hard break.
        if lines[last - 1].break_reason() == parley::layout::BreakReason::Explicit {
            continue;
        }
        let tail = &clusters[last];
        if !tail.iter().any(|(_, _, footnote)| *footnote)
            || tail.iter().any(|(range, _, footnote)| {
                !*footnote && !text[range.clone()].chars().all(is_reference_suffix)
            })
        {
            continue;
        }
        let previous = &clusters[last - 1];
        let tail_width: f32 = tail.iter().map(|(_, advance, _)| advance).sum();
        let available = width - lines[last].metrics().offset;
        let Some(split) = (1..previous.len()).rev().find(|&index| {
            let (range, _, footnote) = &previous[index];
            !footnote
                && !text[range.clone()].chars().all(is_reference_suffix)
                && legal.binary_search(&range.start).is_ok()
                && previous[index..]
                    .iter()
                    .map(|(_, advance, _)| advance)
                    .sum::<f32>()
                    + tail_width
                    <= available
        }) else {
            continue;
        };
        counts[last] += counts[last - 1] - split;
        counts[last - 1] = split;
        changed = true;
    }
    if !changed {
        return;
    }
    let character_counts = clusters
        .iter()
        .flatten()
        .map(|(range, _, _)| text[range.clone()].chars().count())
        .collect::<Vec<_>>();
    let mut offset = 0;
    let mut breaker = layout.break_lines();
    for count in counts {
        let end = offset + count;
        let Ok(count) = u32::try_from(character_counts[offset..end].iter().sum::<usize>()) else {
            return;
        };
        if breaker.break_next_with_length(count).is_none() {
            return;
        }
        breaker.set_prior_line_width(width);
        offset = end;
    }
    breaker.finish();
}

fn shaped_cluster_items(clusters: &[ShapedCluster]) -> Option<Vec<ClusterItem>> {
    let mut items = Vec::with_capacity(clusters.len());
    for (index, cluster) in clusters.iter().enumerate() {
        if !cluster.advance.is_finite()
            || cluster.advance < 0.0
            || !cluster.em.is_finite()
            || cluster.em <= 0.0
        {
            return None;
        }
        let punctuation = punctuation_metrics(cluster);
        let mut boundary_width_after = 0.0;
        let mut boundary_shrink_after = 0.0;
        let mut justifiable_after = false;
        if let Some(next) = clusters.get(index + 1) {
            if should_add_mixed_script_spacing(cluster, next) {
                boundary_width_after += MIXED_SCRIPT_SPACING_EM * cluster.em;
                boundary_shrink_after += MIXED_SCRIPT_SHRINK_EM * cluster.em;
            }
            let next_punctuation = punctuation_metrics(next);
            if punctuation.is_punctuation() && next_punctuation.is_punctuation() {
                let punctuation_compression =
                    (punctuation.trailing + next_punctuation.leading).min(cluster.em * 0.5);
                boundary_width_after -= punctuation_compression;
            }
            justifiable_after = is_cjk_justification_char(cluster.last)
                && is_cjk_justification_char(next.first)
                && !cluster.footnote_reference
                && !next.footnote_reference;
        }
        let (stretch, shrink) = if cluster.is_space {
            (cluster.advance * 0.5, cluster.advance * 0.33)
        } else {
            (0.0, 0.0)
        };
        items.push(ClusterItem {
            width: cluster.advance,
            stretch,
            shrink,
            boundary_width_after,
            boundary_shrink_after,
            line_end_adjustment: -punctuation.trailing,
            hyphen_width_after: cluster.hyphen_width_after,
            clusters: 1,
            break_after: cluster.break_after,
            trimmable: cluster.is_breakable_space,
            justifiable_after,
        });
    }
    Some(items)
}

fn merge_spacing_adjustments(
    clusters: &[ShapedCluster],
    adjustments: &[f32],
) -> Vec<SpacingAdjustment> {
    const EPSILON: f32 = 0.000_1;
    let mut merged: Vec<SpacingAdjustment> = Vec::new();
    for (cluster, amount) in clusters.iter().zip(adjustments.iter().copied()) {
        if cluster.inline_box || cluster.range.is_empty() || amount.abs() <= EPSILON {
            continue;
        }
        if let Some(previous) = merged.last_mut()
            && previous.range.end == cluster.range.start
            && (previous.amount - amount).abs() <= EPSILON
        {
            previous.range.end = cluster.range.end;
        } else {
            merged.push(SpacingAdjustment {
                range: cluster.range.clone(),
                amount,
            });
        }
    }
    merged
}

#[derive(Clone, Copy, Debug, Default)]
struct PunctuationMetrics {
    leading: f32,
    trailing: f32,
}

impl PunctuationMetrics {
    fn is_punctuation(self) -> bool {
        self.leading > f32::EPSILON || self.trailing > f32::EPSILON
    }
}

fn punctuation_metrics(cluster: &ShapedCluster) -> PunctuationMetrics {
    if cluster.inline_box {
        return PunctuationMetrics::default();
    }
    // Curly quotes in proportional Latin fonts should not be treated as
    // full-width CJK punctuation merely because they share a code point.
    let full_width_quote = cluster.advance >= cluster.em * 0.75;
    let leading = if is_opening_punctuation(cluster.first, full_width_quote) {
        cluster.advance * 0.5
    } else if is_centered_punctuation(cluster.first) {
        cluster.advance * 0.25
    } else {
        0.0
    };
    let trailing = if is_closing_punctuation(cluster.last, full_width_quote) {
        cluster.advance * 0.5
    } else if is_centered_punctuation(cluster.last) {
        cluster.advance * 0.25
    } else {
        0.0
    };
    PunctuationMetrics { leading, trailing }
}

fn should_add_mixed_script_spacing(left: &ShapedCluster, right: &ShapedCluster) -> bool {
    if left.inline_box
        || right.inline_box
        || !left.ordinary_baseline
        || !right.ordinary_baseline
        || left.footnote_reference
        || right.footnote_reference
    {
        return false;
    }
    let left_cjk = is_cjk_script(left.last);
    let right_cjk = is_cjk_script(right.first);
    let left_western = is_western_script(left.last);
    let right_western = is_western_script(right.first);
    left_cjk && right_western || left_western && right_cjk
}

fn is_breakable_space(character: char) -> bool {
    character.is_whitespace() && character != '\u{00a0}'
}

fn is_cjk_script(character: char) -> bool {
    matches!(
        character.script(),
        Script::Han | Script::Hiragana | Script::Katakana
    ) || character == '\u{30fc}'
}

fn is_western_script(character: char) -> bool {
    matches!(
        character.script(),
        Script::Latin | Script::Greek | Script::Cyrillic
    ) || character.is_ascii_digit()
        || matches!(character, '#' | '$' | '%' | '&')
}

fn is_cjk_justification_char(character: char) -> bool {
    is_cjk_script(character)
        || is_opening_punctuation(character, true)
        || is_closing_punctuation(character, true)
        || is_centered_punctuation(character)
}

fn is_opening_punctuation(character: char, full_width_quote: bool) -> bool {
    matches!(
        character,
        '\u{300a}'
            | '\u{3008}'
            | '\u{ff08}'
            | '\u{300e}'
            | '\u{300c}'
            | '\u{3010}'
            | '\u{3016}'
            | '\u{3014}'
            | '\u{ff3b}'
            | '\u{ff5b}'
    ) || full_width_quote && matches!(character, '\u{201c}' | '\u{2018}')
}

fn is_closing_punctuation(character: char, full_width_quote: bool) -> bool {
    matches!(
        character,
        '\u{ff0c}'
            | '\u{ff0e}'
            | '\u{3002}'
            | '\u{3001}'
            | '\u{ff1a}'
            | '\u{ff1b}'
            | '\u{300b}'
            | '\u{3009}'
            | '\u{ff09}'
            | '\u{300f}'
            | '\u{300d}'
            | '\u{3011}'
            | '\u{3017}'
            | '\u{3015}'
            | '\u{ff3d}'
            | '\u{ff5d}'
            | '\u{ff1f}'
            | '\u{ff01}'
    ) || full_width_quote && matches!(character, '\u{201d}' | '\u{2019}')
}

fn is_centered_punctuation(character: char) -> bool {
    matches!(character, '\u{00b7}' | '\u{30fb}')
}

pub(crate) fn is_cjk(character: char) -> bool {
    is_cjk_script(character)
        || matches!(
            character as u32,
            0x2E80..=0x2FFF
                | 0x31F0..=0x31FF
                | 0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xAC00..=0xD7AF
                | 0xF900..=0xFAFF
                | 0x20000..=0x323AF
        )
}

fn is_supported_ltr_prose(text: &str) -> bool {
    let mut rtl_count = 0usize;
    let mut ltr_count = 0usize;
    for character in text.chars() {
        if matches!(character, '\n' | '\r' | '\t')
            || (character.is_control()
                && !matches!(character, '\u{00ad}' | '\u{200b}' | '\u{2060}'))
        {
            return false;
        }
        if is_rtl_codepoint(character) {
            rtl_count += 1;
        } else if character.is_alphabetic() || is_cjk(character) {
            ltr_count += 1;
        }
    }
    rtl_count == 0 || rtl_count * 2 < rtl_count + ltr_count
}

fn is_rtl_codepoint(character: char) -> bool {
    matches!(
        character as u32,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x1EE00..=0x1EEFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use parley::{FontContext, InlineBox, InlineBoxKind, LayoutContext, StyleProperty};

    #[test]
    fn footnote_breaks_stay_with_text_across_punctuation_spaces_and_adjacent_markers() {
        for body in [
            "你听到的是他准备讲述的故事。",
            "你听到的是他准备讲述的故事。” ",
            "This is the end of the story. ",
        ] {
            for (marker, suffix) in [
                ("0", ""),
                ("0\u{2060}\u{2060}", ""),
                ("00", ""),
                ("[12]", "。\u{201d}"),
                ("[1][2]", "."),
                ("12", "\u{201d}"),
            ] {
                let text = format!("{body}{marker}{suffix}");
                let measured = text
                    .char_indices()
                    .map(|(start, character)| MeasuredCluster {
                        range: start..start + character.len_utf8(),
                        advance: if character == '\u{2060}' {
                            0.0
                        } else if character.is_ascii() {
                            9.0
                        } else {
                            18.0
                        },
                        em: 18.0,
                        ordinary_baseline: start < body.len(),
                        footnote_reference: start >= body.len()
                            && start < body.len() + marker.len(),
                    })
                    .collect::<Vec<_>>();
                for width in (180..310).step_by(11) {
                    let plan =
                        plan_measured_text(&text, &measured, width as f32, 0.0, 18.0).unwrap();
                    for line in plan.lines.iter().take(plan.lines.len() - 1) {
                        let next = &measured[line.breakpoint as usize];
                        assert!(!next.footnote_reference, "orphan at {width}: {text}");
                        let remainder = text[next.range.start..].trim_start();
                        assert!(
                            !remainder.starts_with(['0', '。', '”']),
                            "detached trailing group: {remainder}"
                        );
                    }
                }
            }
        }
    }

    fn layout_for(text: &str, font_size: f32) -> Layout<TextBrush> {
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::<TextBrush>::new();
        let mut builder = layout_context.ranged_builder(&mut font_context, text, 1.0, false);
        builder.push_default(StyleProperty::FontSize(font_size));
        builder.build(text).into()
    }

    #[test]
    fn forced_breaks_convert_graphemes_to_scalar_lengths() {
        for text in ["e\u{301}xy", "👩\u{200d}🔬xy", "🇨🇳xy"] {
            let mut layout = layout_for(text, 24.);
            layout.break_all_lines(None);
            let ranges = layout
                .lines()
                .flat_map(|line| line.runs())
                .flat_map(|run| run.clusters().map(|c| c.text_range()))
                .collect::<Vec<_>>();
            assert_eq!(ranges.len(), 3, "{text}");
            let make = |count, breakpoint| LineBreak {
                cluster_count: count,
                breakpoint,
                natural_width: 0.,
                adjustment_ratio: 0.,
                badness: 0.,
                hyphenated: false,
            };
            apply_breaks(&mut layout, text, &[make(1, 1), make(2, 3)], 500.).unwrap();
            assert_eq!(layout.get(0).unwrap().text_range(), ranges[0]);
            assert_eq!(
                layout.get(1).unwrap().text_range(),
                ranges[1].start..text.len()
            );
        }
    }

    #[test]
    fn native_wrapping_repairs_marker_and_punctuation_only_tail() {
        for suffix in ["[12].", "12\u{201d}", "[1][2]。"] {
            let body = "This is a longer paragraph ending in a word";
            let text = format!("{body}{suffix}");
            let marker_end = text.len() - text.chars().last().unwrap().len_utf8();
            let mut fonts = FontContext::new();
            let mut context = LayoutContext::<TextBrush>::new();
            let mut builder = context.ranged_builder(&mut fonts, &text, 1.0, false);
            builder.push_default(StyleProperty::FontSize(18.0));
            builder.push(
                StyleProperty::Brush(TextBrush {
                    footnote_reference: true,
                    ..Default::default()
                }),
                body.len()..marker_end,
            );
            let mut layout: Layout<TextBrush> = builder.build(&text).into();
            for width in 140..330 {
                layout.break_all_lines(Some(width as f32));
                repair_trailing_footnote_line(&mut layout, &text, width as f32);
                let after = layout.get(layout.len() - 1).unwrap().text_range();
                assert!(
                    after.start < body.len(),
                    "isolated reference at {width}: {}",
                    &text[after]
                );
            }
            // Force the otherwise font-dependent orphan boundary, then exercise
            // the repair itself (native wrapping may already keep it together).
            let ranges: Vec<_> = layout
                .lines()
                .flat_map(|line| line.runs())
                .flat_map(|run| {
                    run.clusters()
                        .map(|cluster| cluster.text_range())
                        .collect::<Vec<_>>()
                })
                .collect();
            let split = ranges
                .iter()
                .position(|range| range.start == body.len())
                .unwrap();
            let mut breaker = layout.break_lines();
            breaker.break_next_with_length(split as u32).unwrap();
            breaker.set_prior_line_width(240.0);
            breaker
                .break_next_with_length((ranges.len() - split) as u32)
                .unwrap();
            breaker.finish();
            assert_eq!(
                layout.get(layout.len() - 1).unwrap().text_range().start,
                body.len()
            );
            repair_trailing_footnote_line(&mut layout, &text, 240.0);
            let tail = layout.get(layout.len() - 1).unwrap().text_range();
            assert!(text[tail].starts_with("word"));
        }
    }

    #[test]
    fn translated_sentence_prefix_keeps_references_with_prose() {
        let prefix = "为了实现预测输入系统，系统需要词典。";
        let body = "针对这些情况，已有文献报道了高级数据结构，特别是用于预测输入的词典数据结构";
        for marker in ["1", "[1]", "[1][2]"] {
            let text = format!(
                "{prefix}\n{body}{marker}。\n中文排字机项目由此获得了至少五年的充足经费保障。"
            );
            let original_text = text.replace('\n', "");
            let marker_start = prefix.len() + 1 + body.len();
            let mut fonts = FontContext::new();
            let mut context = LayoutContext::<TextBrush>::new();
            let mut builder = context.ranged_builder(&mut fonts, &text, 1.0, false);
            builder.push_default(StyleProperty::FontSize(18.0));
            builder.push(
                StyleProperty::Brush(TextBrush {
                    footnote_reference: true,
                    ..Default::default()
                }),
                marker_start..marker_start + marker.len(),
            );
            let mut layout: Layout<TextBrush> = builder.build(&text).into();
            let mut original = layout_for(&original_text, 18.0);
            for width in 140..600 {
                original.break_all_lines(Some(width as f32));
                let plan = plan_wrapped_with_sentence_prefix(
                    &mut layout,
                    &text,
                    width as f32,
                    Some((&original, &original_text)),
                    true,
                )
                .unwrap();
                assert!(!plan.lines.is_empty());
                let tail = layout
                    .lines()
                    .find(|line| line.text_range().contains(&marker_start))
                    .unwrap()
                    .text_range();
                assert!(
                    tail.start < marker_start,
                    "orphan at {width}: {}",
                    &text[tail]
                );
            }
        }
    }

    #[test]
    fn reference_only_line_before_another_sentence_is_repaired() {
        for body in [
            "紧接着捷报频传，美国陆军和空军又联合注资15万美元，折算至今日已超过150万美元。",
            "Then it paid off again, from the US Army and Air Force.",
        ] {
            for marker in ["1", "[1]。", "[1][2]。"] {
                let text = format!("{body}{marker}\nThe project was fully funded.");
                let mut fonts = FontContext::new();
                let mut context = LayoutContext::<TextBrush>::new();
                let mut builder = context.ranged_builder(&mut fonts, &text, 1.0, false);
                builder.push_default(StyleProperty::FontSize(18.0));
                builder.push(
                    StyleProperty::Brush(TextBrush {
                        footnote_reference: true,
                        ..Default::default()
                    }),
                    body.len()..body.len() + marker.len(),
                );
                let mut layout: Layout<TextBrush> = builder.build(&text).into();
                layout.break_all_lines(Some(2000.0));
                let ranges: Vec<_> = layout
                    .lines()
                    .flat_map(|l| l.runs())
                    .flat_map(|r| r.clusters().map(|c| c.text_range()).collect::<Vec<_>>())
                    .collect();
                let split = ranges.iter().position(|r| r.start == body.len()).unwrap();
                let end = ranges
                    .iter()
                    .position(|r| r.start == body.len() + marker.len() + 1)
                    .unwrap();
                let mut breaker = layout.break_lines();
                for count in [split, end - split, ranges.len() - end] {
                    breaker.break_next_with_length(count as u32).unwrap();
                    breaker.set_prior_line_width(2000.0);
                }
                breaker.finish();
                assert_eq!(layout.get(1).unwrap().text_range().start, body.len());
                repair_trailing_footnote_line(&mut layout, &text, 2000.0);
                assert!(layout.get(1).unwrap().text_range().start < body.len());
                assert_eq!(
                    layout.get(2).unwrap().text_range().start,
                    body.len() + marker.len() + 1
                );
                assert_eq!(
                    layout.get(1).unwrap().break_reason(),
                    parley::layout::BreakReason::Explicit
                );
            }
        }
    }

    #[test]
    fn sentence_split_chinese_with_formulas_keeps_balanced_spacing() {
        let text = "以使用二元语法模型的词级输入为例，候选词具有最大概率。\n在已有输入文本为“very blue”的情况下，“sky”可能是最佳候选词。\n对于使用三元语法模型的短语级输入，如果输入为“8-4-3-0-7-5-9-0”（预期的输入内容为“the sky”），且先前的文本是“fly in”，那么双词候选组将根据得分进行排序。";
        let boxes = [
            InlineBox {
                id: 1,
                kind: InlineBoxKind::InFlow,
                index: text.find("概率").unwrap(),
                width: 90.0,
                height: 22.0,
                baseline: None,
                vertical_align: parley::VerticalAlign::BASELINE,
            },
            InlineBox {
                id: 2,
                kind: InlineBoxKind::InFlow,
                index: text.find("进行排序").unwrap(),
                width: 260.0,
                height: 22.0,
                baseline: None,
                vertical_align: parley::VerticalAlign::BASELINE,
            },
        ];
        let build = |adjustments: &[SpacingAdjustment]| {
            let mut fonts = FontContext::new();
            let mut context = LayoutContext::<TextBrush>::new();
            let mut builder = context.ranged_builder(&mut fonts, text, 1.0, false);
            #[cfg(target_os = "linux")]
            builder.push_default(StyleProperty::FontFamily("Noto Sans CJK SC".into()));
            builder.push_default(StyleProperty::FontSize(18.0));
            for inline_box in &boxes {
                builder.push_inline_box(inline_box.clone());
            }
            for adjustment in adjustments {
                builder.push(
                    StyleProperty::LetterSpacing(adjustment.amount),
                    adjustment.range.clone(),
                );
            }
            builder.build(text).into()
        };
        for width in [400.0, 600.0, 800.0] {
            let mut natural = build(&[]);
            let plan = plan_wrapped_justification(&mut natural, text, width)
                .expect("sentence splitting with inline formulas must retain CJK justification");
            let expected: Vec<_> = natural
                .lines()
                .map(|line| (line.text_range(), line.break_reason()))
                .collect();
            let mut adjusted = build(&plan.adjustments);
            apply_breaks(&mut adjusted, text, &plan.lines, width).unwrap();
            adjusted.align(
                parley::Alignment::Start,
                parley::AlignmentOptions::default(),
            );
            let mut box_count = 0;
            for (line, (range, reason)) in adjusted.lines().zip(expected) {
                assert_eq!(line.text_range(), range);
                assert_eq!(line.break_reason(), reason);
                for item in line.items() {
                    if let crate::text_layout::PositionedLayoutItem::InlineBox(inline_box) = item {
                        box_count += 1;
                        assert!(inline_box.x + inline_box.width <= width + 0.1);
                    }
                }
                if matches!(
                    reason,
                    parley::layout::BreakReason::None | parley::layout::BreakReason::Explicit
                ) {
                    assert!(
                        !plan
                            .adjustments
                            .iter()
                            .any(|a| range.contains(&a.range.start))
                    );
                } else {
                    assert!((positioned_line_content_end(line) - width).abs() < 0.1, "width {width} end {} text {:?}", positioned_line_content_end(line), &text[range.clone()]);
                }
                for run in line.runs() {
                    for cluster in run.clusters() {
                        if &text[cluster.text_range()] == " " {
                            assert!(
                                cluster.advance() < 18.0,
                                "English space expanded to {}",
                                cluster.advance()
                            );
                        }
                    }
                }
            }
            assert_eq!(box_count, boxes.len());
        }
    }

    #[test]
    fn sentence_breaks_share_justification_with_cjk_and_preserve_last_lines() {
        let text = "托马塞洛的推理有相当多的实证支持。\n\n事实上，我们从对非人灵长类动物的研究中得知，这样的实验对于了解语言的起源几乎没有帮助。20世纪70年代，威斯康星大学麦迪逊分校的比较心理学家哈里·哈洛（Harry Harlow）进行了一项臭名昭著的实验。\n\n实验表明，如果恒河猴在隔离环境中长大，它们的行为最终也会受到严重干扰。";
        let name_space = text.find("Harry Harlow").unwrap() + "Harry".len();
        let mut checked_name = false;
        for width in [360.0, 520.0, 800.0] {
            let mut fonts = FontContext::new();
            let mut context = LayoutContext::<TextBrush>::new();
            let mut builder = context.ranged_builder(&mut fonts, text, 1.0, false);
            #[cfg(target_os = "linux")]
            builder.push_default(StyleProperty::FontFamily("Noto Sans CJK SC".into()));
            builder.push_default(StyleProperty::FontSize(18.0));
            let mut natural = builder.build(text).into();
            let plan = plan_wrapped_justification(&mut natural, text, width).unwrap();
            let original_lines: Vec<_> = natural
                .lines()
                .map(|line| {
                    (
                        line.text_range(),
                        line.break_reason(),
                        line.metrics().advance,
                    )
                })
                .collect();
            for line in natural.lines() {
                if matches!(
                    line.break_reason(),
                    parley::layout::BreakReason::None | parley::layout::BreakReason::Explicit
                ) {
                    assert!(
                        !plan
                            .adjustments
                            .iter()
                            .any(|adjustment| line.text_range().contains(&adjustment.range.start))
                    );
                }
                if let Some(space) = plan
                    .adjustments
                    .iter()
                    .find(|adjustment| adjustment.range.start == name_space)
                {
                    if line.text_range().contains(&name_space) {
                        let cjk = plan
                            .adjustments
                            .iter()
                            .find(|adjustment| {
                                line.text_range().contains(&adjustment.range.start)
                                    && text[adjustment.range.clone()]
                                        .chars()
                                        .all(is_cjk_justification_char)
                            })
                            .unwrap();
                        let natural_space = line
                            .runs()
                            .find_map(|run| {
                                run.clusters()
                                    .find(|cluster| cluster.text_range().start == name_space)
                                    .map(|cluster| cluster.advance())
                            })
                            .unwrap();
                        assert!((space.amount - cjk.amount - natural_space * 0.5).abs() < 0.01);
                        checked_name = true;
                    }
                }
            }
            let mut fonts = FontContext::new();
            let mut context = LayoutContext::<TextBrush>::new();
            let mut builder = context.ranged_builder(&mut fonts, text, 1.0, false);
            #[cfg(target_os = "linux")]
            builder.push_default(StyleProperty::FontFamily("Noto Sans CJK SC".into()));
            builder.push_default(StyleProperty::FontSize(18.0));
            for adjustment in &plan.adjustments {
                builder.push(
                    StyleProperty::LetterSpacing(adjustment.amount),
                    adjustment.range.clone(),
                );
            }
            let mut adjusted = builder.build(text).into();
            apply_breaks(&mut adjusted, text, &plan.lines, width).unwrap();
            adjusted.align(
                parley::Alignment::Start,
                parley::AlignmentOptions::default(),
            );
            for (line, (range, reason, advance)) in adjusted.lines().zip(original_lines) {
                assert_eq!(line.text_range(), range);
                assert_eq!(line.break_reason(), reason);
                if matches!(
                    reason,
                    parley::layout::BreakReason::None | parley::layout::BreakReason::Explicit
                ) {
                    assert!((line.metrics().advance - advance).abs() < 0.01);
                } else {
                    assert!((positioned_line_content_end(line) - width).abs() < 0.1, "width {width} end {} text {:?}", positioned_line_content_end(line), &text[range.clone()]);
                }
            }
        }
        assert!(checked_name);
    }

    #[test]
    fn accepts_cjk_and_uses_unicode_line_boundaries() {
        let text = "\u{4e2d}\u{6587}\u{6392}\u{7248}\u{9700}\u{8981}\u{6b63}\u{786e}\u{7684}\u{65ad}\u{884c}\u{673a}\u{4f1a}";
        let mut layout = layout_for(text, 18.0);
        let plan = plan_optimized(&mut layout, text, 75.0, 0.0, 18.0, &HashMap::new())
            .expect("CJK prose should use optimized line breaking");

        assert!(plan.lines.len() > 1);
        assert_eq!(
            plan.lines
                .iter()
                .map(|line| line.cluster_count)
                .sum::<u32>(),
            u32::try_from(text.chars().count()).unwrap()
        );
        assert!(!plan.adjustments.is_empty());
    }

    #[test]
    fn adds_spacing_at_cjk_western_boundaries() {
        let text = "\u{4e2d}\u{6587}abc\u{4e2d}\u{6587}";
        let mut layout = layout_for(text, 18.0);
        let plan = plan_optimized(&mut layout, text, 400.0, 0.0, 18.0, &HashMap::new())
            .expect("mixed prose should produce a plan");

        assert_eq!(plan.lines.len(), 1);
        assert!(
            plan.adjustments
                .iter()
                .filter(|item| item.amount > 0.0)
                .count()
                >= 2
        );
    }

    #[test]
    fn rebuilt_layout_reproduces_justified_cjk_lines() {
        let text = "\u{4e2d}\u{6587}\u{6392}\u{7248}\u{9700}\u{8981}\u{6b63}\u{786e}\u{7684}\u{65ad}\u{884c}\u{673a}\u{4f1a}";
        let width = 75.0;
        let mut natural = layout_for(text, 18.0);
        let plan = plan_optimized(&mut natural, text, width, 0.0, 18.0, &HashMap::new())
            .expect("CJK prose should produce a plan");

        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::<TextBrush>::new();
        let mut builder = layout_context.ranged_builder(&mut font_context, text, 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        for adjustment in &plan.adjustments {
            builder.push(
                StyleProperty::LetterSpacing(adjustment.amount),
                adjustment.range.clone(),
            );
        }
        let mut adjusted = builder.build(text).into();
        apply_breaks(&mut adjusted, text, &plan.lines, width).expect("breaks should apply");

        assert_eq!(adjusted.len(), plan.lines.len());
        assert!(
            adjusted
                .lines()
                .take(adjusted.len().saturating_sub(1))
                .all(|line| (line.metrics().inline_max_coord - width).abs() < 0.01)
        );
    }

    #[test]
    fn compresses_cjk_punctuation_without_rewriting_text() {
        let text = "\u{4e2d}\u{6587}\u{ff0c}\u{3002}\u{6b63}\u{6587}";
        let mut layout = layout_for(text, 18.0);
        let plan = plan_optimized(&mut layout, text, 400.0, 0.0, 18.0, &HashMap::new())
            .expect("CJK punctuation should remain optimizable");

        assert!(plan.adjustments.iter().any(|item| item.amount < 0.0));
        assert_eq!(
            plan.lines
                .iter()
                .map(|line| line.cluster_count)
                .sum::<u32>(),
            u32::try_from(text.chars().count()).unwrap()
        );
    }

    #[test]
    fn keeps_non_breaking_spaces_out_of_break_candidates() {
        let text = "keep\u{00a0}together across ordinary words";
        let mut layout = layout_for(text, 18.0);
        let plan = plan_optimized(&mut layout, text, 180.0, 0.0, 18.0, &HashMap::new())
            .expect("NBSP prose should remain optimizable");
        let nbsp_cluster =
            u32::try_from(text[..text.find('\u{00a0}').unwrap()].chars().count()).unwrap() + 1;

        assert!(
            plan.lines
                .iter()
                .all(|line| line.breakpoint != nbsp_cluster)
        );
    }

    #[test]
    fn maps_selected_discretionary_hyphens_back_to_source_offsets() {
        let text = "hyphenation";
        let offset = 6;
        let mut layout = layout_for(text, 18.0);
        layout.break_all_lines(None);
        let line = layout.get(0).unwrap();
        let mut prefix_width = 0.0;
        for run in line.runs() {
            for cluster in run.clusters() {
                if cluster.text_range().end > offset {
                    break;
                }
                prefix_width += cluster.advance();
            }
        }
        let hyphen_width = 5.0;
        let breaks = HashMap::from([(offset, hyphen_width)]);

        let plan = plan_optimized(
            &mut layout,
            text,
            prefix_width + hyphen_width,
            0.0,
            18.0,
            &breaks,
        )
        .expect("the discretionary break should be selected");

        assert_eq!(plan.hyphen_offsets, [Some(offset), None]);
        assert!(plan.lines[0].hyphenated);
    }

    #[test]
    fn optimized_breaks_count_inline_boxes_as_indivisible_items() {
        let text = "中文排版需要正确的断行机会";
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::<TextBrush>::new();
        let mut builder = layout_context.ranged_builder(&mut font_context, text, 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_inline_box(InlineBox {
            id: 7,
            kind: InlineBoxKind::InFlow,
            index: "中文排版".len(),
            width: 36.0,
            height: 18.0,
            baseline: None,
            vertical_align: parley::VerticalAlign::BASELINE,
        });
        let mut layout = builder.build(text).into();
        let plan = plan_optimized(&mut layout, text, 75.0, 0.0, 18.0, &HashMap::new())
            .expect("inline boxes should remain optimizable");

        assert!(plan.lines.len() > 1);
        assert_eq!(
            plan.lines
                .iter()
                .map(|line| line.cluster_count)
                .sum::<u32>(),
            u32::try_from(text.chars().count()).unwrap() + 1
        );
        assert!(
            plan.adjustments
                .iter()
                .all(|adjustment| !adjustment.range.is_empty())
        );
        apply_breaks(&mut layout, text, &plan.lines, 75.0)
            .expect("breaks should include the inline box");
    }

    #[test]
    fn rejects_rtl_and_hard_breaks() {
        assert!(!is_supported_ltr_prose("abc\u{05d0}\u{05d1}\u{05d2}"));
        assert!(!is_supported_ltr_prose("two\tcolumns"));
        assert!(!is_supported_ltr_prose("two\nparagraphs"));
    }
}
