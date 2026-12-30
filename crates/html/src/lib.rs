//! Shared HTML/CSS to format-neutral reading IR parser.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rebook_publication::{
    Block, BlockStyle, CaptionPosition, FigureBlock, HyphenationMode, ImageBlock, ImageLength,
    ImageStyle, Inline, InlineImageAlignment, InlineImageRun, InlineRole, LinkRole, MathRun,
    NoteBlock, NoteBlockKind, PublicationUrl, QuoteBlock, Rgba, Section, SectionAnchor,
    SeparatorBlock, SourceAnchor, SourceRange, SpineItem, SpineItemId, TableBlock, TableCell,
    TableRow, TextAlignment, TextBaseline, TextBlock, TextBlockKind, TextLanguage, TextRun,
    TextStyle,
};
use roxmltree::{Document, Node};
use thiserror::Error;

mod css_imports;
mod decoration;
mod font_size;
mod fixed;
pub use fixed::fixed_viewport;

mod drop_caps;
mod mathml;

/// Compatibility key for formula notes stored before native MathML.
pub fn legacy_mathml_note_latex(markup: &str) -> Option<String> {
    mathml::legacy_note_latex(markup)
}
mod page_markers;
mod offscreen;
mod recognized_tables;
pub use recognized_tables::{parse_recognized_table, validate_recognized_table};
mod font_faces;
pub use font_faces::FontTraits;
mod image_context;
mod image_sources;
#[cfg(test)]
mod media_context_tests;
#[cfg(test)]
mod semantic_structures_tests;
#[cfg(test)]
mod reader_regressions;
mod media_semantics;
mod nested_media;
mod preceding_figures;
mod paragraph_lists;
mod definition_lists;
mod paragraph_groups;
mod style_query;
mod css_selectors;
use css_selectors::Selector;
mod table_captions;
mod structured_figures;
use font_size::FontSize;
use style_query::{NodeStyleCache, RuleIndex};

#[derive(Debug, Error)]
pub enum HtmlError {
    #[error("invalid HTML in {resource}: {message}")]
    InvalidDocument { resource: String, message: String },
    #[error(transparent)]
    Publication(#[from] rebook_publication::PublicationError),
}

pub type EmbeddedResolver = std::sync::Arc<dyn Fn(&str) -> Option<PublicationUrl> + Send + Sync>;

/// Publication-level semantic hints that cannot be derived reliably from one HTML resource.
#[derive(Clone, Copy, Default)]
pub struct SectionParseHints<'a> {
    pub embedded: Option<&'a EmbeddedResolver>,
    /// Reader-owned page spacing replaces body margins, leaving child styles intact.
    pub ignore_body_margins: bool,
    /// The publication navigation identifies this entire resource as Notes/Endnotes.
    pub note_section: bool,
    /// Resources identified exclusively as notes by the publication TOC.
    pub note_documents: Option<&'a HashSet<String>>,
    /// Known navigation resources and ancestor chapter targets, not guessed filenames.
    pub navigation_documents: &'a [PublicationUrl],
    pub ancestor_targets: &'a [PublicationUrl],
    /// Explicit TOC destinations must never be absorbed into a media caption.
    pub heading_targets: &'a [PublicationUrl],
    /// On-demand access to adjacent content referenced by legacy footnote links.
    pub linked_footnote_document: Option<&'a dyn Fn(&PublicationUrl) -> Option<String>>,
}

mod linked_footnotes;
mod one_way_notes;
pub use one_way_notes::is_notes_title;

fn classify_footnote_links(
    document: &Document<'_>,
    base: &PublicationUrl,
    hints: SectionParseHints<'_>,
    definitions: &mut HashSet<roxmltree::NodeId>,
) -> HashMap<usize, LinkRole> {
    let anchors = document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("a"))
        .collect::<Vec<_>>();
    let mut roles = anchors
        .iter()
        .filter_map(|node| explicit_link_role(*node).map(|role| (node.range().start, role)))
        .collect::<HashMap<_, _>>();
    let by_fragment = document
        .descendants()
        .filter(Node::is_element)
        .filter_map(|node| node_fragment(node).map(|fragment| (fragment.to_owned(), node)))
        .collect::<HashMap<_, _>>();
    let targets = anchors
        .iter()
        .map(|node| attribute_local(*node, "href").and_then(|href| base.resolve(href).ok()))
        .collect::<Vec<_>>();
    // Some EPUBs put an empty ID anchor immediately before the actual link,
    // on both the reference and definition sides. Index these associations
    // without extending a target's scope to unrelated following prose.
    let mut links_by_fragment = HashMap::<&str, Vec<Node<'_, '_>>>::new();
    for node in anchors
        .iter()
        .copied()
        .filter(|node| attribute_local(*node, "href").is_some())
    {
        if let Some(fragment) = footnote_reference_fragment(node) {
            links_by_fragment.entry(fragment).or_default().push(node);
        }
    }

    // Table legends can link back to just the first cell using a symbol.
    // Establish one exact reciprocal pair before accepting other cells.
    let mut table_symbols = HashSet::new();
    for (index, node) in anchors.iter().copied().enumerate() {
        let cell = table_symbol(node);
        if cell.is_none() && media_return_link(node)
            && roles.get(&node.range().start) != Some(&LinkRole::FootnoteReference)
        {
            roles.insert(node.range().start, LinkRole::Normal);
            continue;
        }
        let Some(source_fragment) = footnote_reference_fragment(node) else {
            continue;
        };
        let Some(target) = targets[index].as_ref() else {
            continue;
        };
        if target.path() != base.path() {
            continue;
        }
        let Some(target_fragment) = target.fragment() else {
            continue;
        };
        let Some(&target_node) = by_fragment.get(target_fragment) else {
            continue;
        };
        let Some(counterpart) = target_node
            .descendants()
            .chain(
                links_by_fragment
                    .get(target_fragment)
                    .into_iter()
                    .flatten()
                    .copied(),
            )
            .find(|candidate| {
                if !candidate.is_element()
                    || !candidate.tag_name().name().eq_ignore_ascii_case("a")
                    || candidate.range().start == node.range().start
                    || media_return_link(*candidate)
                    || !matching_footnote_markers(node, *candidate)
                {
                    return false;
                }
                attribute_local(*candidate, "href")
                    .and_then(|href| base.resolve(href).ok())
                    .is_some_and(|candidate_target| {
                        candidate_target.path() == base.path()
                            && candidate_target.fragment() == Some(source_fragment)
                    })
            })
        else {
            continue;
        };

        if let Some((table, marker)) = cell {
            if link_has_preceding_block_text(counterpart)
                || !counterpart.ancestors().any(|n| n.has_tag_name("p")
                    && node_text(n).chars().any(char::is_alphanumeric))
                || explicit_link_role(node) == Some(LinkRole::Normal)
            {
                continue;
            }
            table_symbols.insert((table, target_fragment, marker));
            roles.entry(node.range().start).or_insert(LinkRole::FootnoteReference);
            roles.entry(counterpart.range().start).or_insert(LinkRole::FootnoteBacklink);
            continue;
        }
        let node_has_prose_before = link_has_preceding_block_text(node);
        let counterpart_has_prose_before = link_has_preceding_block_text(counterpart);
        let (reference, backlink) = match (node_has_prose_before, counterpart_has_prose_before) {
            (true, false) => (node, counterpart),
            (false, true) => (counterpart, node),
            _ if node.range().start <= counterpart.range().start => (node, counterpart),
            _ => (counterpart, node),
        };
        roles
            .entry(reference.range().start)
            .or_insert(LinkRole::FootnoteReference);
        roles
            .entry(backlink.range().start)
            .or_insert(LinkRole::FootnoteBacklink);
    }
    if !table_symbols.is_empty() {
        for (&node, target) in anchors.iter().zip(&targets) {
            if !roles.contains_key(&node.range().start)
                && let Some(target) = target
                && target.path() == base.path()
                && let Some(id) = target.fragment()
                && let Some((table, marker)) = table_symbol(node)
                && table_symbols.contains(&(table, id, marker))
            {
                roles.insert(node.range().start, LinkRole::FootnoteReference);
            }
        }
    }
    let pending = one_way_notes::collect(
        &anchors, &targets, &by_fragment, base, hints, &mut roles, definitions,
    );
    if let Some(load) = hints.linked_footnote_document {
        linked_footnotes::classify(document, base, load, &mut roles, pending, hints.note_documents);
    }
    roles
}

fn footnote_reference_fragment<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    if let Some(fragment) = node_fragment(node) {
        return Some(fragment);
    }
    let mut sibling = node.prev_sibling();
    while let Some(candidate) = sibling {
        if candidate.is_text() && candidate.text().is_some_and(|text| text.trim().is_empty()) {
            sibling = candidate.prev_sibling();
            continue;
        }
        let is_empty_anchor = candidate.is_element()
            && candidate.tag_name().name().eq_ignore_ascii_case("a")
            && attribute_local(candidate, "href").is_none()
            && node_text(candidate).trim().is_empty();
        return is_empty_anchor.then(|| node_fragment(candidate)).flatten();
    }
    None
}

fn explicit_link_role(node: Node<'_, '_>) -> Option<LinkRole> {
    let tokens = [
        attribute_local(node, "type"),
        attribute_local(node, "role"),
        attribute_local(node, "rel"),
    ];
    for token in tokens
        .into_iter()
        .flatten()
        .flat_map(str::split_ascii_whitespace)
    {
        match token.to_ascii_lowercase().as_str() {
            "noteref" | "doc-noteref" => return Some(LinkRole::FootnoteReference),
            "backlink" | "doc-backlink" => {
                // doc-backlink also returns from a figure/table caption to its mention.
                // Such a link must not turn a complete media container into a footnote.
                if media_return_link(node) {
                    return Some(LinkRole::Normal);
                }
                return Some(LinkRole::FootnoteBacklink);
            }
            _ => {}
        }
    }
    None
}

fn table_symbol(node: Node<'_, '_>) -> Option<(roxmltree::NodeId, String)> {
    let cell = node.ancestors().find(|n| n.has_tag_name("td") || n.has_tag_name("th"))?;
    let table = cell.ancestors().find(|n| n.has_tag_name("table"))?;
    let text = node_text(node);
    rebook_publication::is_note_symbol(&text).then(|| (table.id(), text.trim().to_owned()))
}

fn media_return_link(node: Node<'_, '_>) -> bool {
    if node.ancestors().any(is_semantic_footnote_definition) {
        return false;
    }
    node.ancestors().skip(1).any(|parent| {
        matches!(parent.tag_name().name(), "figcaption" | "figure" | "caption" | "table")
    })
}

fn is_semantic_footnote_definition(node: Node<'_, '_>) -> bool {
    [attribute_local(node, "type"), attribute_local(node, "role")]
        .into_iter()
        .flatten()
        .flat_map(str::split_ascii_whitespace)
        .any(|token| {
            matches!(
                token.to_ascii_lowercase().as_str(),
                "footnote" | "doc-footnote" | "endnote" | "doc-endnote"
            )
        })
}

fn node_fragment<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    attribute_local(node, "id")
        .or_else(|| attribute_local(node, "name"))
        .map(str::trim)
        .filter(|fragment| !fragment.is_empty())
}

fn matching_footnote_markers(left: Node<'_, '_>, right: Node<'_, '_>) -> bool {
    let marker = |node: Node<'_, '_>| {
        let text = node
            .descendants()
            .filter(Node::is_text)
            .filter_map(|text| text.text())
            .collect::<String>();
        normalize_footnote_marker(&text)
    };
    marker(left)
        .zip(marker(right))
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(&right))
}

fn normalize_footnote_marker(marker: &str) -> Option<String> {
    let marker = marker.trim().trim_end_matches(['.', '．']).trim();
    let marker = marker
        .trim_start_matches(['[', '(', '（', '【'])
        .trim_end_matches([']', ')', '）', '】'])
        .trim_end_matches(['.', '．'])
        .trim();
    let compact = !marker.is_empty()
        && marker.chars().count() <= 8
        && marker.chars().all(|character| {
            character.is_alphanumeric() || matches!(character, '*' | '†' | '‡' | '§' | '¶' | '＊' | '※')
        });
    compact.then(|| marker.to_owned())
}

fn link_has_preceding_block_text(link: Node<'_, '_>) -> bool {
    let Some(block) = link.ancestors().skip(1).find(|ancestor| {
        ancestor.is_element()
            && is_block_boundary(ancestor.tag_name().name().to_ascii_lowercase().as_str())
    }) else {
        return false;
    };
    block
        .descendants()
        .take_while(|descendant| descendant.range().start < link.range().start)
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .any(|text| !text.trim().is_empty())
}

pub fn parse_section(
    xml: &str,
    descriptor: &SpineItem,
    load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
) -> Result<Section, HtmlError> {
    parse_section_with_image_classifier(xml, descriptor, load_stylesheet, |_| false)
}

/// Parses one HTML section while allowing its publication container to identify decorative
/// image resources from intrinsic metadata that is unavailable to the HTML layer.
pub fn parse_section_with_image_classifier(
    xml: &str,
    descriptor: &SpineItem,
    load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
    is_decorative_separator_image: impl FnMut(&PublicationUrl) -> bool,
) -> Result<Section, HtmlError> {
    parse_section_with_hints_and_image_classifier(
        xml,
        descriptor,
        load_stylesheet,
        is_decorative_separator_image,
        SectionParseHints::default(),
    )
}

/// Parses one HTML section with publication-level semantic hints and image classification.
pub fn parse_section_with_hints_and_image_classifier(
    xml: &str,
    descriptor: &SpineItem,
    load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
    is_decorative_separator_image: impl FnMut(&PublicationUrl) -> bool,
    hints: SectionParseHints,
) -> Result<Section, HtmlError> {
    parse_section_with_image_metadata(
        xml,
        descriptor,
        load_stylesheet,
        is_decorative_separator_image,
        |_| None,
        hints,
    )
}

/// Image metadata is queried only for structurally plausible leading markers.
/// Implementations should read headers in the section parsing worker, not pixels.
pub fn parse_section_with_image_metadata(
    xml: &str,
    descriptor: &SpineItem,
    load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
    is_decorative_separator_image: impl FnMut(&PublicationUrl) -> bool,
    image_dimensions: impl FnMut(&PublicationUrl) -> Option<[u32; 2]>,
    hints: SectionParseHints,
) -> Result<Section, HtmlError> {
    parse_section_with_resource_metadata(xml, descriptor, load_stylesheet,
        is_decorative_separator_image, image_dimensions, |_| None, hints)
}

/// Resource metadata stays in the parsing worker; fonts are queried only for
/// families used by the current document and never retained as rendering assets.
pub fn parse_section_with_resource_metadata(
    xml: &str,
    descriptor: &SpineItem,
    load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
    is_decorative_separator_image: impl FnMut(&PublicationUrl) -> bool,
    image_dimensions: impl FnMut(&PublicationUrl) -> Option<[u32; 2]>,
    font_metadata: impl FnMut(&PublicationUrl) -> Option<FontTraits>,
    hints: SectionParseHints,
) -> Result<Section, HtmlError> {
    parse_section_with_canvas(
        xml,
        descriptor,
        load_stylesheet,
        is_decorative_separator_image,
        image_dimensions,
        font_metadata,
        hints,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn parse_section_with_canvas(
    xml: &str,
    descriptor: &SpineItem,
    mut load_stylesheet: impl FnMut(&PublicationUrl) -> Option<String>,
    mut is_decorative_separator_image: impl FnMut(&PublicationUrl) -> bool,
    mut image_dimensions: impl FnMut(&PublicationUrl) -> Option<[u32; 2]>,
    mut font_metadata: impl FnMut(&PublicationUrl) -> Option<FontTraits>,
    hints: SectionParseHints,
    canvas: Option<&mut Option<rebook_publication::FixedDocument>>,
) -> Result<Section, HtmlError> {
    #[cfg(debug_assertions)]
    let profile_started = std::time::Instant::now();
    let document = Document::parse(xml).map_err(|error| HtmlError::InvalidDocument {
        resource: descriptor.href.to_string(),
        message: error.to_string(),
    })?;
    #[cfg(debug_assertions)]
    let document_finished = profile_started.elapsed();
    let mut styles = StyleSheet::from_document_with_fonts(&document, &descriptor.href, &mut load_stylesheet, &mut font_metadata);
    styles.embedded = hints.embedded.cloned();
    styles.capture_fixed = canvas.is_some();
    if hints.ignore_body_margins {
        styles.ignore_body_margins = true;
        styles.cascaded_cache.get_mut().clear();
    }
    #[cfg(debug_assertions)]
    let styles_finished = profile_started.elapsed();
    let root = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "body")
        .unwrap_or_else(|| document.root_element());
    let mut definitions = HashSet::new();
    let footnote_links = classify_footnote_links(&document, &descriptor.href, hints, &mut definitions);
    #[cfg(debug_assertions)]
    let links_finished = profile_started.elapsed();
    let mut parser = ReadingIrParser::new(
        descriptor.id.clone(),
        descriptor.href.clone(),
        styles,
        footnote_links,
        &mut is_decorative_separator_image,
    );
    parser.numbered_definitions = definitions;
    parser.enable_math_delimiters = document_enables_math_delimiters(&document);
    if !hints.note_section {
        parser.inferred_lists = paragraph_lists::detect(
            root,
            &parser.styles,
            &descriptor.href,
            &mut image_dimensions,
        );
    }
    parser.navigation_documents.extend(
        hints
            .navigation_documents
            .iter()
            .map(|h| h.path().to_owned()),
    );
    parser
        .ancestor_targets
        .extend(hints.ancestor_targets.iter().map(ToString::to_string));
    parser.heading_fragments.extend(
        hints
            .heading_targets
            .iter()
            .filter(|h| h.path() == descriptor.href.path())
            .filter_map(|h| h.fragment().map(str::to_owned)),
    );
    parser.queue_node_anchors(root);
    if hints.note_section {
        parser.parse_note_section_children(root)?;
    } else {
        parser.parse_children(root)?;
    }

    if parser.blocks.is_empty() && !parser.suppressed_content {
        let style = parser.styles.block_style(root, BlockStyle::default());
        parser.push_text_block(root, TextBlockKind::Paragraph, style)?;
    }

    page_markers::annotate(root, &mut parser);
    let heading_nodes = parser
        .anchors
        .iter()
        .filter(|anchor| parser.heading_fragments.contains(&anchor.fragment))
        .map(|anchor| anchor.source.node.clone())
        .collect();
    media_semantics::resolve_quoted_captions(&mut parser.blocks, &heading_nodes);
    structured_figures::attach_sources(&mut parser.blocks);

    #[cfg(debug_assertions)]
    if std::env::var_os("TORTO_PROFILE_HTML").is_some() {
        eprintln!(
            "HTML {} document={:.2}ms styles={:.2}ms links={:.2}ms body={:.2}ms quotes={:.2}ms quote_nodes={} indented_quote_nodes={} blocks={}",
            descriptor.href,
            document_finished.as_secs_f64() * 1000.0,
            (styles_finished - document_finished).as_secs_f64() * 1000.0,
            (links_finished - styles_finished).as_secs_f64() * 1000.0,
            (profile_started.elapsed() - links_finished).as_secs_f64() * 1000.0,
            parser.quote_elapsed.as_secs_f64() * 1000.0,
            parser.quote_nodes,
            parser.indented_quote_nodes,
            parser.blocks.len()
        );
    }
    if let Some(output) = canvas {
        parser.fixed_text.capture(root, &parser.blocks, &parser.styles);
        *output = Some(fixed::fixed_document(
            &document,
            &descriptor.href,
            &parser.styles,
            parser.fixed_text,
        )?);
    }
    Ok(Section {
        id: descriptor.id.clone(),
        href: descriptor.href.clone(),
        blocks: parser.blocks,
        anchors: parser.anchors,
    })
}

#[derive(Clone, Copy)]
struct IndentedQuoteCandidate {
    inset: f32,
    attribution: bool,
}

struct ReadingIrParser<'a> {
    fixed_text: fixed::Mapping,
    inferred_lists: HashMap<roxmltree::NodeId, paragraph_lists::ListItem>,
    // Nodes and styles are immutable for the lifetime of one section parse.
    indented_quote_candidates: HashMap<roxmltree::NodeId, Option<IndentedQuoteCandidate>>,
    failed_indented_quotes: HashSet<roxmltree::NodeId>,
    #[cfg(debug_assertions)]
    quote_elapsed: std::time::Duration,
    #[cfg(debug_assertions)]
    quote_nodes: usize,
    #[cfg(debug_assertions)]
    indented_quote_nodes: usize,
    section_id: SpineItemId,
    section_href: PublicationUrl,
    next_node: u64,
    blocks: Vec<Block>,
    anchors: Vec<SectionAnchor>,
    pending_anchors: Vec<String>,
    seen_anchors: HashSet<String>,
    styles: StyleSheet,
    footnote_links: HashMap<usize, LinkRole>,
    numbered_definitions: HashSet<roxmltree::NodeId>,
    paragraph_list_indents: Vec<f32>,
    suppressed_content: bool,
    inside_breadcrumb: bool,
    inside_hidden_content: bool,
    image_width_contexts: HashMap<roxmltree::NodeId, image_context::ImageContext>,
    navigation_documents: HashSet<String>,
    ancestor_targets: HashSet<String>,
    heading_fragments: HashSet<String>,
    inside_quote: bool,
    inside_nested_media: bool,
    inside_note_definition: bool,
    enable_math_delimiters: bool,
    is_decorative_separator_image: &'a mut dyn FnMut(&PublicationUrl) -> bool,
}

impl<'a> ReadingIrParser<'a> {
    fn new(
        section_id: SpineItemId,
        section_href: PublicationUrl,
        styles: StyleSheet,
        footnote_links: HashMap<usize, LinkRole>,
        is_decorative_separator_image: &'a mut dyn FnMut(&PublicationUrl) -> bool,
    ) -> Self {
        Self {
            fixed_text: Default::default(),
            inferred_lists: HashMap::new(),
            indented_quote_candidates: HashMap::new(),
            failed_indented_quotes: HashSet::new(),
            #[cfg(debug_assertions)]
            quote_elapsed: std::time::Duration::ZERO,
            #[cfg(debug_assertions)]
            quote_nodes: 0,
            #[cfg(debug_assertions)]
            indented_quote_nodes: 0,
            section_id,
            section_href,
            next_node: 0,
            blocks: Vec::new(),
            anchors: Vec::new(),
            pending_anchors: Vec::new(),
            seen_anchors: HashSet::new(),
            styles,
            footnote_links,
            numbered_definitions: HashSet::new(),
            paragraph_list_indents: Vec::new(),
            suppressed_content: false,
            inside_breadcrumb: false,
            inside_hidden_content: false,
            image_width_contexts: HashMap::new(),
            navigation_documents: HashSet::new(),
            ancestor_targets: HashSet::new(),
            heading_fragments: HashSet::new(),
            inside_quote: false,
            inside_nested_media: false,
            inside_note_definition: false,
            enable_math_delimiters: false,
            is_decorative_separator_image,
        }
    }

    fn parse_children(&mut self, parent: Node<'_, '_>) -> Result<(), HtmlError> {
        let children = parent.children().collect::<Vec<_>>();
        let mut index = 0;
        while index < children.len() {
            let node = children[index];
            if node.is_element() {
                if let Some(consumed) = self.try_parse_text_figure(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(consumed) = self.try_parse_table_caption_group(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(consumed) = self.try_parse_preceding_image_figure(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(captions) = inferred_figure_caption_sibling(
                    &children,
                    index,
                    &self.footnote_links,
                    &self.styles,
                    &self.heading_fragments,
                ) {
                    self.parse_inferred_figure_group(node, &children[captions.clone()])?;
                    index = captions.end;
                    continue;
                }
                if note_section_starts_at(node, &children[index + 1..], &self.footnote_links) {
                    self.parse_note_section_nodes(&children[index..])?;
                    break;
                }
                #[cfg(debug_assertions)]
                let quote_started = std::time::Instant::now();
                let quote = self.try_parse_sibling_quote(parent, &children[index..])?;
                #[cfg(debug_assertions)]
                {
                    self.quote_elapsed += quote_started.elapsed();
                }
                if let Some(consumed) = quote {
                    index += consumed;
                    continue;
                }
                self.parse_node(node)?;
            }
            index += 1;
        }
        Ok(())
    }

    fn parse_inferred_figure_group(
        &mut self,
        image: Node<'_, '_>,
        captions: &[Node<'_, '_>],
    ) -> Result<(), HtmlError> {
        let image_start = self.blocks.len();
        self.parse_node(image)?;
        // An authored <br> next to an image can emit its own paragraph.
        // Keep it and its anchors, but don't let it mask an inferred caption.
        let parsed = &self.blocks[image_start..];
        let parsed_as_images = parsed.iter().any(|block| matches!(block, Block::Image(_)))
            && parsed.iter().all(|block| match block {
                Block::Image(_) => true,
                Block::Text(text) if text.kind == TextBlockKind::Paragraph => {
                    text.content.iter().all(|inline| match inline {
                        Inline::Break => true,
                        Inline::Text(run) => run.link.is_none()
                            && run.style.inline_role == InlineRole::Normal
                            && run.text.trim().is_empty(),
                        _ => false,
                    })
                }
                _ => false,
            });

        for node in captions.iter().copied().filter(Node::is_element) {
            let caption_start = self.blocks.len();
            self.parse_node(node)?;
            if parsed_as_images {
                for block in &mut self.blocks[caption_start..] {
                    if let Block::Text(caption) = block
                        && caption.kind == TextBlockKind::Paragraph
                    {
                        caption.kind = TextBlockKind::Caption;
                    }
                }
            }
        }
        if parsed_as_images && captions.iter().filter(|node| node.is_element()).count() > 1 {
            let parsed = self.blocks.split_off(image_start);
            self.blocks.extend(nested_media::group_images_and_captions(
                parsed,
                BlockStyle::default(),
            ));
        }
        Ok(())
    }

    fn parse_note_section_children(&mut self, parent: Node<'_, '_>) -> Result<(), HtmlError> {
        let children = parent.children().collect::<Vec<_>>();
        self.parse_note_section_nodes(&children)
    }

    fn parse_note_section_nodes(&mut self, nodes: &[Node<'_, '_>]) -> Result<(), HtmlError> {
        // Note regions can be discovered after the section-wide list scan.
        // Invalidate only the derived candidates; keep the existing note parser
        // and its source-node allocation unchanged, including fallback entries.
        for node in nodes.iter().flat_map(|node| node.descendants()) {
            self.inferred_lists.remove(&node.id());
        }
        let mut index = 0;
        while index < nodes.len() {
            let node = nodes[index];
            if !node.is_element() {
                index += 1;
                continue;
            }
            if note_entry_starts_at(node, &self.footnote_links, true) {
                let end = nodes[index + 1..]
                    .iter()
                    .position(|candidate| {
                        candidate.is_element()
                            && (note_entry_starts_at(*candidate, &self.footnote_links, true)
                                || is_note_subsection_heading(*candidate))
                    })
                    .map_or(nodes.len(), |offset| index + 1 + offset);
                self.parse_grouped_note_nodes(&nodes[index..end], NoteBlockKind::Section)?;
                index = end;
                continue;
            }
            let block_start = self.blocks.len();
            self.parse_node(node)?;
            self.wrap_blocks(block_start, NoteBlockKind::Section);
            index += 1;
        }
        Ok(())
    }

    fn parse_note_definition_nodes(&mut self, nodes: &[Node<'_, '_>]) -> Result<(), HtmlError> {
        self.parse_grouped_note_nodes(nodes, NoteBlockKind::Definition)
    }

    fn parse_grouped_note_nodes(
        &mut self,
        nodes: &[Node<'_, '_>],
        kind: NoteBlockKind,
    ) -> Result<(), HtmlError> {
        let block_start = self.blocks.len();
        let previous = self.inside_note_definition;
        self.inside_note_definition = true;
        for node in nodes.iter().copied().filter(Node::is_element) {
            if let Err(error) = self.parse_node(node) {
                self.inside_note_definition = previous;
                return Err(error);
            }
        }
        self.inside_note_definition = previous;
        self.wrap_blocks(block_start, kind);
        Ok(())
    }

    fn parse_implicit_note_container(&mut self, container: Node<'_, '_>) -> Result<(), HtmlError> {
        let nodes = container.children().collect::<Vec<_>>();
        let mut index = 0;
        while index < nodes.len() {
            let node = nodes[index];
            if !node.is_element() {
                index += 1;
                continue;
            }
            if note_entry_starts_at(node, &self.footnote_links, false) {
                let end = nodes[index + 1..]
                    .iter()
                    .position(|candidate| {
                        candidate.is_element()
                            && note_entry_starts_at(*candidate, &self.footnote_links, false)
                    })
                    .map_or(nodes.len(), |offset| index + 1 + offset);
                self.parse_note_definition_nodes(&nodes[index..end])?;
                index = end;
                continue;
            }
            self.parse_node(node)?;
            index += 1;
        }
        Ok(())
    }

    fn wrap_blocks(&mut self, block_start: usize, kind: NoteBlockKind) {
        let blocks = self.blocks.split_off(block_start);
        if blocks.is_empty() {
            return;
        }
        let source = combined_block_source(&blocks);
        self.blocks.push(Block::Note(NoteBlock {
            kind,
            blocks,
            source,
        }));
    }

    fn parse_block_container(&mut self, container: Node<'_, '_>) -> Result<(), HtmlError> {
        if !self.inside_quote
            && has_pullquote_semantics(container)
            && !has_descendant_image(container)
            && !container.descendants().any(|n| {
                n.is_element()
                    && matches!(
                        n.tag_name().name(),
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table"
                    )
            })
        {
            return self.parse_semantic_quote(container);
        }
        if self.try_parse_structural_quote(container)? {
            return Ok(());
        }
        let group_start = self.blocks.len();
        let group_candidate = !self.inside_quote && !self.inside_note_definition
            && paragraph_groups::candidate(container);
        let mut style = self.styles.block_style(container, BlockStyle::default());
        if container.has_tag_name("div") && structured_figures::code_paragraph(container) {
            style.code_role = Some(rebook_publication::CodeRole::Candidate);
        }
        let text_style = self
            .styles
            .text_style_for_block(container, TextBlockKind::Paragraph);
        let inherited_link = nested_media::ancestor_link(container, &self.section_href);
        let mut collector = InlineCollector::new(false);
        let inline_caption = container
            .tag_name()
            .name()
            .eq_ignore_ascii_case("figcaption")
            && node_has_visible_text(container);

        let children = container.children().collect::<Vec<_>>();
        let mut clears = Vec::new();
        let mut index = 0;
        while index < children.len() {
            let child = children[index];
            if child.is_element()
                && !(inline_caption
                    && child.tag_name().name().eq_ignore_ascii_case("img")
                    && !self.styles.image_establishes_block_layout(child))
                && (is_block_boundary(child.tag_name().name().to_ascii_lowercase().as_str())
                    || child.tag_name().name().eq_ignore_ascii_case("br"))
            {
                self.push_collected_text_block(
                    TextBlockKind::Paragraph,
                    style.clone(),
                    std::mem::replace(&mut collector, InlineCollector::new(false)),
                );
                if !node_has_visible_text(child) && !has_descendant_image(child) {
                    let clear = clear_float_value(&self.styles.cascaded_properties(child), || {
                        self.styles.is_rtl(child)
                    });
                    if clear != 0 {
                        clears.push((self.blocks.len(), clear));
                    }
                }
                if let Some(consumed) = self.try_parse_text_figure(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(consumed) = self.try_parse_table_caption_group(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(consumed) = self.try_parse_preceding_image_figure(&children[index..])? {
                    index += consumed;
                    continue;
                }
                if let Some(captions) = inferred_figure_caption_sibling(
                    &children,
                    index,
                    &self.footnote_links,
                    &self.styles,
                    &self.heading_fragments,
                ) {
                    self.parse_inferred_figure_group(child, &children[captions.clone()])?;
                    index = captions.end;
                    continue;
                }
                if note_section_starts_at(child, &children[index + 1..], &self.footnote_links) {
                    self.parse_note_section_nodes(&children[index..])?;
                    break;
                }
                if let Some(consumed) =
                    self.try_parse_sibling_quote(container, &children[index..])?
                {
                    index += consumed;
                    continue;
                }
                self.parse_node(child)?;
                index += 1;
                continue;
            }
            if self.inside_nested_media
                && child.is_element()
                && nested_media::contains_blocks(child)
            {
                self.push_collected_text_block(
                    TextBlockKind::Paragraph,
                    style.clone(),
                    std::mem::replace(&mut collector, InlineCollector::new(false)),
                );
                self.queue_node_anchors(child);
                self.parse_block_container(child)?;
                index += 1;
                continue;
            }
            if child.is_element() && has_descendant_image(child) && !inline_caption {
                self.push_collected_text_block(
                    TextBlockKind::Paragraph,
                    style.clone(),
                    std::mem::replace(&mut collector, InlineCollector::new(false)),
                );
                self.queue_node_anchors(child);
                self.push_text_block(child, TextBlockKind::Paragraph, style.clone())?;
                index += 1;
                continue;
            }
            if child.is_element() {
                self.queue_node_anchors(child);
                self.queue_descendant_anchors(child);
            }
            collect_inline_node(
                child,
                text_style,
                inherited_link.as_ref(),
                &InlineParseContext::new(&self.section_href, &self.styles, &self.footnote_links)
                    .with_inline_images(inline_caption)
                    .with_hidden_content(self.inside_hidden_content || self.inside_note_definition)
                    .with_math_delimiters(self.enable_math_delimiters),
                &mut collector,
            );
            index += 1;
        }
        self.push_collected_text_block(TextBlockKind::Paragraph, style, collector);
        if self.blocks.len() > group_start + 1
            && !matches!(
                container.tag_name().name(),
                "body" | "main" | "article" | "section"
            )
            && let Some(combined) = combined_block_source(&self.blocks[group_start..])
        {
            let end_source = combined.end;
            for fragment in [attribute_local(container, "id"), attribute_local(container, "name")]
                .into_iter()
                .flatten()
                .map(str::trim)
                .filter(|fragment| !fragment.is_empty() && !self.heading_fragments.contains(*fragment))
            {
                let end_fragment = format!("\0end:{fragment}");
                if !self.anchors.iter().any(|a| a.fragment == end_fragment) {
                    self.anchors.push(SectionAnchor {
                        page_label: None,
                        fragment: end_fragment,
                        source: end_source.clone(),
                    });
                }
            }
        }
        for (at, clear) in clears {
            if let Some(Block::Text(text)) = self.blocks.get_mut(at) { text.style.clear_floats |= clear; }
        }
        if group_candidate {
            paragraph_groups::mark(&mut self.blocks[group_start..], container.range().start as u64 + 1);
        }
        if let Some(label) = floating_label(container, &self.styles)
            && let [Block::Text(first), Block::Text(second), ..] = &mut self.blocks[group_start..]
            && first.kind == TextBlockKind::Paragraph && second.kind == TextBlockKind::Paragraph
            && text_block_text_for_label(first) == label
        {
            first.style.floating_label = Some(label.chars().count() as u32);
        }
        Ok(())
    }

    fn parse_footnote_definition(&mut self, note: Node<'_, '_>) -> Result<(), HtmlError> {
        let block_start = self.blocks.len();
        let previous = self.inside_note_definition;
        self.inside_note_definition = true;
        let result = self.parse_block_container(note);
        self.inside_note_definition = previous;
        result?;
        for block in &mut self.blocks[block_start..] {
            mark_block_as_footnote_definition(block);
        }
        self.wrap_blocks(block_start, NoteBlockKind::Definition);
        Ok(())
    }

    fn try_parse_sibling_quote(
        &mut self,
        container: Node<'_, '_>,
        siblings: &[Node<'_, '_>],
    ) -> Result<Option<usize>, HtmlError> {
        if !self.inside_note_definition
            && siblings
                .first()
                .is_some_and(|node| self.inferred_lists.contains_key(&node.id()))
        {
            return Ok(None);
        }
        if let Some(consumed) = self.try_parse_indented_attributed_quote(container, siblings)? {
            return Ok(Some(consumed));
        }
        const MIN_ATTRIBUTED_BODY_BLOCKS: usize = 1;
        const MIN_UNATTRIBUTED_BODY_BLOCKS: usize = 2;

        let mut body = Vec::new();
        let mut reference_layout = None;
        let mut reference_text_style = None;
        let mut reference_tag = None::<String>;
        let mut stanza_break_after = Vec::new();
        let mut pending_stanza_break = None;
        let mut body_has_distinct_typography = false;
        let mut body_has_vertical_boundary = false;
        let mut last_body_consumed = 0;

        for (index, node) in siblings.iter().copied().enumerate() {
            #[cfg(debug_assertions)]
            {
                self.quote_nodes += 1;
            }
            if node.is_text() {
                if node.text().is_some_and(|text| text.trim().is_empty()) {
                    continue;
                }
                break;
            }
            if !node.is_element() {
                continue;
            }
            if node.tag_name().name().eq_ignore_ascii_case("br") && !body.is_empty() {
                pending_stanza_break = Some(body.len() - 1);
                continue;
            }
            if !self.inside_note_definition && self.inferred_lists.contains_key(&node.id())
                || !is_quote_text_candidate(node)
                || is_numbered_media_paragraph(node)
            {
                break;
            }

            let block_style = self.styles.block_style(node, BlockStyle::default());
            if block_style.align == TextAlignment::End {
                if body.len() < MIN_ATTRIBUTED_BODY_BLOCKS
                    || !self.styles.has_sibling_quote_attribution_role(
                        node,
                        reference_layout.expect("quote body layout exists"),
                        reference_text_style.expect("quote body text style exists"),
                        body_has_vertical_boundary,
                    )
                {
                    break;
                }
                if let Some(previous) = pending_stanza_break.take()
                    && stanza_break_after.last().copied() != Some(previous)
                {
                    stanza_break_after.push(previous);
                }
                self.parse_quote_nodes_with_stanza_breaks(
                    container,
                    &body,
                    Some(node),
                    &stanza_break_after,
                )?;
                return Ok(Some(index + 1));
            }

            let Some(layout) = self.styles.grouped_quote_body_layout(node) else {
                break;
            };
            let text_style = self
                .styles
                .text_style_for_block(node, TextBlockKind::Paragraph);
            let tag = node.tag_name().name().to_ascii_lowercase();
            if let (Some(reference_layout), Some(reference_tag)) =
                (reference_layout, reference_tag.as_ref())
                && (tag != *reference_tag || !layout.compatible_with(reference_layout))
            {
                break;
            }

            if let Some(previous) = pending_stanza_break.take()
                && stanza_break_after.last().copied() != Some(previous)
            {
                stanza_break_after.push(previous);
            }
            reference_layout.get_or_insert(layout);
            reference_text_style.get_or_insert(text_style);
            reference_tag.get_or_insert(tag);
            body_has_distinct_typography |= self.styles.has_distinct_quote_typography(node);
            body_has_vertical_boundary |= layout.has_vertical_boundary();
            body.push(node);
            last_body_consumed = index + 1;
        }

        if body.len() >= MIN_UNATTRIBUTED_BODY_BLOCKS
            && body_has_distinct_typography
            && body_has_vertical_boundary
        {
            self.parse_quote_nodes_with_stanza_breaks(container, &body, None, &stanza_break_after)?;
            return Ok(Some(last_body_consumed));
        }

        Ok(None)
    }

    fn try_parse_indented_attributed_quote(
        &mut self,
        container: Node<'_, '_>,
        siblings: &[Node<'_, '_>],
    ) -> Result<Option<usize>, HtmlError> {
        if siblings
            .first()
            .is_some_and(|node| self.failed_indented_quotes.contains(&node.id()))
        {
            return Ok(None);
        }
        let mut body = Vec::new();
        let mut body_inset = None::<f32>;
        for (index, node) in siblings.iter().copied().enumerate() {
            #[cfg(debug_assertions)]
            {
                self.indented_quote_nodes += 1;
            }
            if node.is_text() {
                if node.text().is_some_and(|text| text.trim().is_empty()) {
                    continue;
                }
                break;
            }
            if !node.is_element() {
                continue;
            }
            let Some(candidate) = self.indented_quote_candidate(node) else {
                break;
            };
            let inset = candidate.inset;
            if candidate.attribution {
                if body_inset.is_some_and(|start| inset <= start + 0.5) {
                    self.parse_quote_nodes(container, &body, Some(node))?;
                    return Ok(Some(index + 1));
                }
                break;
            }
            // Whole-paragraph margin/padding only: ordinary first-line indents
            // are not evidence of a quotation. Typography and decoration are irrelevant.
            if inset < 4.0
                || body_inset
                    .is_some_and(|start| (inset - start).abs() > 4.0_f32.max(start.abs() * 0.25))
            {
                break;
            }
            body_inset.get_or_insert(inset);
            body.push(node);
        }
        if let Some(start) = body_inset.filter(|start| start.is_finite()) {
            // A failed scan is reusable only for the identical reference inset.
            // "Compatible" insets are not transitive: restarting at a different
            // inset can admit a later paragraph or attribution that failed here.
            for node in body {
                if self.indented_quote_candidates[&node.id()]
                    .is_some_and(|candidate| candidate.inset.to_bits() == start.to_bits())
                {
                    self.failed_indented_quotes.insert(node.id());
                }
            }
        }
        Ok(None)
    }

    fn indented_quote_candidate(&mut self, node: Node<'_, '_>) -> Option<IndentedQuoteCandidate> {
        if !self.inside_note_definition && self.inferred_lists.contains_key(&node.id()) {
            return None;
        }
        if let Some(candidate) = self.indented_quote_candidates.get(&node.id()) {
            return *candidate;
        }
        let eligible = (node.tag_name().name().eq_ignore_ascii_case("p")
            || node.tag_name().name().eq_ignore_ascii_case("div"))
            && node_has_visible_text(node)
            && !is_numbered_media_paragraph(node)
            && !node.descendants().skip(1).any(|child| {
                if !child.is_element() {
                    return false;
                }
                let name = child.tag_name().name().to_ascii_lowercase();
                if name == "img" {
                    self.styles.image_establishes_block_layout(child)
                } else {
                    is_block_boundary(&name)
                        || matches!(name.as_str(), "svg" | "table" | "video" | "object")
                }
            });
        let candidate = eligible.then(|| IndentedQuoteCandidate {
            inset: self.styles.quote_layout_metrics(node).start,
            attribution: self.styles.block_style(node, BlockStyle::default()).align
                == TextAlignment::End,
        });
        self.indented_quote_candidates.insert(node.id(), candidate);
        candidate
    }

    fn parse_node(&mut self, node: Node<'_, '_>) -> Result<(), HtmlError> {
        let start = self.blocks.len();
        self.parse_node_inner(node)?;
        if self.styles.capture_fixed && !self.inside_hidden_content && !self.inside_breadcrumb
            && let Some(blocks) = self.blocks.get(start..)
        {
            self.fixed_text.capture(node, blocks, &self.styles);
        }
        Ok(())
    }

    fn parse_node_inner(&mut self, node: Node<'_, '_>) -> Result<(), HtmlError> {
        let name = node.tag_name().name().to_ascii_lowercase();
        if matches!(name.as_str(), "style" | "head")
            || (name == "script" && math_tex_script_mode(node).is_none())
        {
            return Ok(());
        }
        if name == "math" || (name == "script" && math_tex_script_mode(node).is_some()) {
            self.queue_node_anchors(node);
            let mut style = self.styles.block_style(node, BlockStyle::default());
            if is_display_math_element(node) {
                style.align = TextAlignment::Center;
                style.margin_before = style.margin_before.max(12.0);
                style.margin_after = style.margin_after.max(12.0);
            }
            self.push_text_block(node, TextBlockKind::Paragraph, style)?;
            return Ok(());
        }
        if !self.inside_hidden_content && !self.inside_note_definition
            && self.styles.visually_hidden(node)
            && !node.descendants().filter(Node::is_element).any(|n|
                is_semantic_footnote_definition(n)
                    || self.numbered_definitions.contains(&n.id())
                    || is_implicit_note_container(n, &self.footnote_links)
                    || note_entry_starts_at(n, &self.footnote_links, false))
        {
            // Consume the same source IDs as the old parser, without publishing
            // hidden fallback content or scheduling any resource decoding.
            let start = self.blocks.len();
            let anchors = self.anchors.len();
            let pending = std::mem::take(&mut self.pending_anchors);
            self.inside_hidden_content = true;
            let result = self.parse_node(node);
            self.inside_hidden_content = false;
            self.blocks.truncate(start);
            self.anchors.truncate(anchors);
            self.pending_anchors = pending;
            self.suppressed_content = true;
            return result;
        }
        if name == "nav" && should_suppress_navigation(node, &self.styles) {
            self.suppressed_content = true;
            return Ok(());
        }
        if !self.inside_breadcrumb
            && media_semantics::is_navigation_breadcrumb(
                node,
                &self.section_href,
                &self.footnote_links,
                &self.navigation_documents,
                &self.ancestor_targets,
                &self.styles,
                &self.heading_fragments,
            )
        {
            // Allocate the same source nodes as before filtering. Saved reading
            // positions, annotations and translations must not shift when a
            // navigation-only paragraph disappears from the visible flow.
            let block_start = self.blocks.len();
            let anchor_start = self.anchors.len();
            let pending = std::mem::take(&mut self.pending_anchors);
            self.inside_breadcrumb = true;
            let result = self.parse_node(node);
            self.inside_breadcrumb = false;
            self.blocks.truncate(block_start);
            self.anchors.truncate(anchor_start);
            self.pending_anchors = pending;
            result?;
            self.suppressed_content = true;
            return Ok(());
        }
        if name != "p" {
            self.paragraph_list_indents.clear();
        }
        self.queue_node_anchors(node);
        if page_markers::is_marker(node) {
            self.queue_descendant_anchors(node);
            if node_has_visible_text(node) {
                let start = self.blocks.len();
                let style = self.styles.block_style(node, BlockStyle::default());
                self.push_text_block(node, TextBlockKind::Paragraph, style)?;
                if self.blocks.len() > start && let Block::Text(text) = self.blocks.remove(start) {
                    let mut separator = SeparatorBlock::rule();
                    separator.kind = rebook_publication::SeparatorKind::Symbols;
                    separator.text = Some(text);
                    self.blocks.insert(start, Block::Separator(separator));
                }
            }
            self.suppressed_content = true;
            return Ok(());
        }
        if is_semantic_footnote_definition(node) {
            self.parse_footnote_definition(node)?;
            return Ok(());
        }
        if !self.inside_note_definition && is_implicit_note_container(node, &self.footnote_links) {
            self.parse_implicit_note_container(node)?;
            return Ok(());
        }
        if !self.inside_note_definition
            && (self.numbered_definitions.contains(&node.id())
                || note_entry_starts_at(node, &self.footnote_links, false))
        {
            self.inferred_lists.remove(&node.id());
            self.parse_note_definition_nodes(&[node])?;
            return Ok(());
        }
        if matches!(name.as_str(), "p" | "div") && self.try_parse_symbol_separator(node)? {
            return Ok(());
        }
        if matches!(name.as_str(), "p" | "div") && !node_has_visible_text(node)
            && !has_descendant_image(node) && !node.descendants().skip(1).any(|n| n.is_element() && matches!(n.tag_name().name(), "p" | "div" | "table" | "br" | "hr" | "math" | "svg" | "li"))
            && page_markers::has_spacing(&self.styles, node)
        {
            self.queue_descendant_anchors(node);
            if name == "p" { self.allocate_node(); }
            let mut style = self.styles.block_style(node, BlockStyle::default());
            let properties = self.styles.cascaded_properties(node);
            let spacing = self.styles.quote_layout_metrics(node);
            style.margin_before = spacing.before;
            style.margin_after = spacing.after;
            style.line_height = properties.get("height").or_else(|| properties.get("min-height")).and_then(|value| css_length(value)).unwrap_or(0.0).max(0.0) / 16.0;
            let mut separator = SeparatorBlock::spacing(style);
            separator.kind = rebook_publication::SeparatorKind::AuthoredSpacing;
            if ["border", "border-top", "border-bottom"].iter().any(|key| self.styles.cascaded_properties(node).get(*key).is_some_and(|v| !matches!(v.trim(), "none" | "0" | "0px"))) { separator.kind = rebook_publication::SeparatorKind::Rule; }
            self.blocks.push(Block::Separator(separator));
            return Ok(());
        }
        if name == "p" && self.try_parse_nested_media(node)? {
            return Ok(());
        }
        match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name[1..].parse::<u8>().unwrap_or(1);
                let style = self.styles.block_style(
                    node,
                    BlockStyle {
                        margin_before: 32.0,
                        margin_after: 8.0,
                        indent: 0.0,
                        line_height: 1.3,
                        ..BlockStyle::default()
                    },
                );
                self.push_text_block(node, TextBlockKind::Heading(level), style)?;
            }
            "p" => {
                if (!self.inferred_lists.contains_key(&node.id()) || self.inside_note_definition)
                    && (!has_descendant_image(node) || node_has_visible_text(node))
                    && !is_numbered_media_paragraph(node)
                    && (has_pullquote_semantics(node)
                        || self.styles.has_standalone_quote_layout(node)
                            && self.styles.has_distinct_quote_typography(node))
                {
                    self.parse_standalone_quote(node)?;
                } else {
                    let mut style = self.styles.block_style(node, BlockStyle::default());
                    if !self.inside_quote && is_authored_spacing_paragraph(node) {
                        self.queue_descendant_anchors(node);
                        self.blocks
                            .push(Block::Separator(SeparatorBlock::spacing(style)));
                        return Ok(());
                    }
                    if contains_display_math(node) && has_only_math_content(node) {
                        style.align = TextAlignment::Center;
                        style.margin_before = style.margin_before.max(12.0);
                        style.margin_after = style.margin_after.max(12.0);
                    }
                    let has_marker = has_explicit_paragraph_list_marker(node);
                    let markerless_nested_item = !has_marker
                        && style.indent < -0.5
                        && self.paragraph_list_indents.first().is_some_and(|root| {
                            let indent = style
                                .margin_start_fraction
                                .mul_add(1_000.0, style.margin_start);
                            indent > *root + 4.0
                        });
                    let kind = if self.inside_nested_media
                        && is_inferred_figure_caption(node, &self.styles)
                    {
                        TextBlockKind::Caption
                    } else if !self.inside_quote
                        && !self.inside_note_definition
                        && let Some(item) = self.inferred_lists.get(&node.id())
                    {
                        style.list_group = Some(item.group);
                        style.authored_list_marker = Some(item.prefix_chars);
                        TextBlockKind::ListItem {
                            ordered: item.ordered,
                            ordinal: item.ordinal,
                            depth: item.depth,
                            marker_visible: false,
                        }
                    } else if has_marker || markerless_nested_item {
                        TextBlockKind::ListItem {
                            ordered: false,
                            ordinal: 1,
                            depth: self.paragraph_list_depth(style.clone()),
                            marker_visible: has_marker,
                        }
                    } else {
                        self.paragraph_list_indents.clear();
                        TextBlockKind::Paragraph
                    };
                    if matches!(kind, TextBlockKind::ListItem { .. })
                        && style.authored_list_marker.is_none()
                    {
                        style.indent = 0.0;
                    }
                    if kind == TextBlockKind::Paragraph && structured_figures::code_paragraph(node) {
                        style.code_role = Some(rebook_publication::CodeRole::Candidate);
                    }
                    let start = self.blocks.len();
                    self.push_text_block(node, kind, style)?;
                    if kind == TextBlockKind::Paragraph {
                        definition_lists::recover_glossary(node, &mut self.blocks, start);
                    }
                }
            }
            "blockquote" => self.parse_semantic_quote(node)?,
            "pre" | "code" => {
                let style = self.styles.block_style(
                    node,
                    BlockStyle {
                        line_height: 1.35,
                        ..BlockStyle::default()
                    },
                );
                self.push_text_block(node, TextBlockKind::Preformatted, style)?;
            }
            "table" => self.parse_table(node),
            "figure" => self.parse_figure(node)?,
            "nav" => self.parse_block_container(node)?,
            name if is_generic_block_container(name) => {
                if !self.try_parse_media_container(node)? {
                    self.parse_block_container(node)?;
                }
            }
            "ul" => self.parse_list(node, false, 0)?,
            "ol" => self.parse_list(node, true, 0)?,
            "dl" => self.parse_definition_list(node, 0)?,
            "dt" => self.parse_definition_entry(node, true, 0)?,
            "dd" => self.parse_definition_entry(node, false, 0)?,
            "img" | "image" => self.push_image(node, None, true)?,
            "hr" if self
                .styles
                .cascaded_properties(node)
                .contains_key("background-image") =>
            {
                self.blocks.push(Block::Separator(SeparatorBlock::spacing(
                    self.styles.block_style(node, BlockStyle::default()),
                )));
            }
            "hr" => self.blocks.push(Block::Separator(if self.inside_quote {
                SeparatorBlock::rule_in_quote()
            } else {
                SeparatorBlock::rule()
            })),
            "br" => self.blocks.push(Block::LineBreak),
            _ => self.parse_children(node)?,
        }
        Ok(())
    }

    fn try_parse_symbol_separator(&mut self, node: Node<'_, '_>) -> Result<bool, HtmlError> {
        if self.inside_quote
            || self.inside_note_definition
            || has_pullquote_semantics(node)
            || node.ancestors().filter(Node::is_element).any(|ancestor| {
                matches!(
                    ancestor.tag_name().name(),
                    "blockquote"
                        | "figure"
                        | "figcaption"
                        | "table"
                        | "td"
                        | "th"
                        | "ul"
                        | "ol"
                        | "li"
                        | "dl"
                        | "dt"
                        | "dd"
                        | "pre"
                        | "code"
                        | "nav"
                        | "aside"
                )
            })
            || node
                .descendants()
                .skip(1)
                .filter(Node::is_element)
                .any(|child| {
                    matches!(
                        child.tag_name().name(),
                        "p" | "div"
                            | "br"
                            | "img"
                            | "image"
                            | "svg"
                            | "math"
                            | "a"
                            | "sup"
                            | "sub"
                            | "code"
                            | "table"
                    )
                })
        {
            return Ok(false);
        }
        let compact = node
            .descendants()
            .filter(Node::is_text)
            .filter_map(|n| n.text())
            .flat_map(str::chars)
            .filter(|c| !c.is_whitespace() && !matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}'))
            .take(33)
            .collect::<String>();
        let chars = compact.chars().collect::<Vec<_>>();
        let decorative_hidden = node.ancestors().filter(Node::is_element).any(|ancestor|
            attribute_local(ancestor, "aria-hidden").is_some_and(|value| value.trim().eq_ignore_ascii_case("true")));
        let edge_rule = ["border-top", "border-bottom"].iter().any(|name| {
            self.styles.cascaded_properties(node).get(*name).is_some_and(|value| {
                let value = value.trim();
                !value.is_empty() && !matches!(value, "none" | "0" | "0px")
                    && !value.split_whitespace().any(|part| matches!(part, "none" | "hidden" | "transparent"))
            })
        });
        if chars.is_empty() && decorative_hidden && (edge_rule || self.styles.has_visual_boundary(node)) {
            let mut separator = SeparatorBlock::rule();
            separator.style = self.styles.block_style(node, BlockStyle::default());
            self.blocks.push(Block::Separator(separator));
            return Ok(true);
        }
        if chars.is_empty() || chars.len() > 32 {
            return Ok(false);
        }
        let repeated = chars.len() >= 3
            && matches!(chars[0], '*' | '＊' | '※' | '•' | '⁂' | '⁎' | '✻' | '✽')
            && chars.iter().all(|c| *c == chars[0]);
        let weak = matches!(compact.as_str(), "▲" | "◆" | "❦" | "❧")
            || (chars.len() >= 3
                && chars
                    .iter()
                    .all(|c| matches!(c, '-' | '—' | '–' | '─' | '━' | '_')))
            || (compact.ends_with('▲')
                && chars.len() >= 4
                && chars[..chars.len() - 1]
                    .iter()
                    .all(|c| matches!(c, '-' | '—' | '─')));
        let aria_separator = decorative_hidden && !chars.iter().any(|ch| ch.is_alphanumeric());
        if !repeated && !weak && !aria_separator {
            return Ok(false);
        }
        let style = self.styles.block_style(node, BlockStyle::default());
        if weak && !aria_separator {
            let centered = style.align == TextAlignment::Center
                || node.children().filter(Node::is_element).any(|child| {
                    self.styles.block_style(child, BlockStyle::default()).align
                        == TextAlignment::Center
                });
            let previous = node.prev_siblings().skip(1).find(Node::is_element);
            let next = node.next_siblings().skip(1).find(Node::is_element);
            let prose = |neighbor: Option<Node<'_, '_>>| {
                neighbor.is_some_and(|n| {
                    n.tag_name().name() == "p"
                        && n.descendants()
                            .filter(Node::is_text)
                            .filter_map(|n| n.text())
                            .map(|s| s.chars().count())
                            .sum::<usize>()
                            >= 40
                })
            };
            let has_rule = previous.is_some_and(|n| n.tag_name().name() == "hr")
                || next.is_some_and(|n| n.tag_name().name() == "hr");
            if !centered
                || !((prose(previous)
                    && prose(next)
                    && (style.margin_before >= 8.0 || style.margin_after >= 8.0))
                    || has_rule)
            {
                return Ok(false);
            }
        }
        self.push_text_block(node, TextBlockKind::Paragraph, style.clone())?;
        if let Some(Block::Text(text)) = self.blocks.last().cloned() {
            *self.blocks.last_mut().expect("symbol text exists") =
                Block::Separator(SeparatorBlock {
                    kind: rebook_publication::SeparatorKind::Symbols,
                    text: Some(text),
                    in_quote: false,
                    image: None,
                    style,
                });
            return Ok(true);
        }
        Ok(false)
    }

    fn try_parse_structural_quote(&mut self, container: Node<'_, '_>) -> Result<bool, HtmlError> {
        let children = container
            .children()
            .filter(Node::is_element)
            .collect::<Vec<_>>();
        if children.len() < 2
            || container.children().any(|child| {
                child.is_text() && child.text().is_some_and(|text| !text.trim().is_empty())
            })
            || children.iter().any(|child| {
                !is_quote_text_candidate(*child) || is_numbered_media_paragraph(*child)
            })
        {
            return Ok(false);
        }

        let attribution = *children.last().expect("quote candidates are non-empty");
        let attribution_style = self.styles.block_style(attribution, BlockStyle::default());
        if attribution_style.align != TextAlignment::End {
            return Ok(false);
        }
        let body = &children[..children.len() - 1];
        if body.iter().any(|node| {
            self.styles.block_style(*node, BlockStyle::default()).align == TextAlignment::End
        }) {
            return Ok(false);
        }

        let attribution_start = effective_start_offset(attribution_style);
        let body_has_role_style = body.iter().any(|node| {
            let style = self.styles.block_style(*node, BlockStyle::default());
            let text_style = self
                .styles
                .text_style_for_block(*node, TextBlockKind::Paragraph);
            text_style.italic || effective_start_offset(style) > attribution_start + 4.0
        });
        if !body_has_role_style || !self.styles.has_visual_boundary(container) {
            return Ok(false);
        }

        self.parse_quote_nodes(container, body, Some(attribution))?;
        Ok(true)
    }

    fn parse_semantic_quote(&mut self, quote: Node<'_, '_>) -> Result<(), HtmlError> {
        let children = quote
            .children()
            .filter(Node::is_element)
            .filter(|child| {
                is_quote_text_candidate(*child)
                    || matches!(
                        child.tag_name().name().to_ascii_lowercase().as_str(),
                        "cite" | "footer"
                    )
            })
            .collect::<Vec<_>>();
        if children.is_empty() {
            let start = self.blocks.len();
            let mut style = self.styles.block_style(quote, BlockStyle::default());
            apply_default_blockquote_margin(&mut style);
            let previously_inside_quote = self.inside_quote;
            self.inside_quote = true;
            let parse_result = self.push_text_block(quote, TextBlockKind::Blockquote, style);
            self.inside_quote = previously_inside_quote;
            parse_result?;
            let mut body = self
                .blocks
                .drain(start..)
                .filter_map(|block| match block {
                    Block::Text(block) => Some(block),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if let Some(source) = quote_source_range(&body, None) {
                self.blocks.push(Block::Quote(QuoteBlock {
                    body: std::mem::take(&mut body),
                    attribution: None,
                    source: Some(source),
                }));
            }
            return Ok(());
        }

        let last = *children.last().expect("semantic quote has children");
        let last_name = last.tag_name().name().to_ascii_lowercase();
        let last_is_attribution = matches!(last_name.as_str(), "cite" | "footer")
            || (children.len() > 1
                && !last.has_tag_name("pre")
                && self.styles.block_style(last, BlockStyle::default()).align
                    == TextAlignment::End);
        let (body, attribution) = if last_is_attribution {
            (&children[..children.len() - 1], Some(last))
        } else {
            (children.as_slice(), None)
        };
        self.parse_quote_nodes(quote, body, attribution)
    }

    fn parse_standalone_quote(&mut self, node: Node<'_, '_>) -> Result<(), HtmlError> {
        let start = self.blocks.len();
        let style = self.styles.block_style(node, BlockStyle::default());
        let previously_inside_quote = self.inside_quote;
        self.inside_quote = true;
        let parse_result = self.push_text_block(node, TextBlockKind::Blockquote, style);
        self.inside_quote = previously_inside_quote;
        parse_result?;
        let parsed = self.blocks.drain(start..).collect::<Vec<_>>();
        let mut body = parsed
            .into_iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block),
                block => {
                    // Mixed-content quotes can also contain block-level images.
                    self.blocks.push(block);
                    None
                }
            })
            .collect::<Vec<_>>();
        if let Some(source) = quote_source_range(&body, None) {
            self.blocks.push(Block::Quote(QuoteBlock {
                body: std::mem::take(&mut body),
                attribution: None,
                source: Some(source),
            }));
        }
        Ok(())
    }

    fn parse_quote_nodes(
        &mut self,
        container: Node<'_, '_>,
        body_nodes: &[Node<'_, '_>],
        attribution_node: Option<Node<'_, '_>>,
    ) -> Result<(), HtmlError> {
        self.parse_quote_nodes_with_stanza_breaks(container, body_nodes, attribution_node, &[])
    }

    fn parse_quote_nodes_with_stanza_breaks(
        &mut self,
        container: Node<'_, '_>,
        body_nodes: &[Node<'_, '_>],
        attribution_node: Option<Node<'_, '_>>,
        stanza_break_after: &[usize],
    ) -> Result<(), HtmlError> {
        let start = self.blocks.len();
        let previously_inside_quote = self.inside_quote;
        self.inside_quote = true;
        let parse_result: Result<(), HtmlError> = (|| {
            for node in body_nodes.iter().copied().chain(attribution_node) {
                // The enclosing structure has already established the quote roles. Parsing the
                // child through `parse_node` would run standalone quote detection again and turn a
                // class such as `prosequote1` into a nested Quote, which drops its sibling source
                // when the outer quote collects text blocks.
                self.queue_node_anchors(node);
                let style = self.styles.block_style(node, BlockStyle::default());
                let kind = if node.has_tag_name("pre") {
                    TextBlockKind::Preformatted
                } else {
                    TextBlockKind::Paragraph
                };
                self.push_text_block(node, kind, style)?;
            }
            Ok(())
        })();
        self.inside_quote = previously_inside_quote;
        parse_result?;
        let mut parsed = self.blocks.drain(start..).collect::<Vec<_>>();
        let attribution = attribution_node.and_then(|node| match parsed.pop() {
            Some(Block::Text(mut block)) => {
                block.kind = TextBlockKind::QuoteAttribution;
                if node.tag_name().name().eq_ignore_ascii_case("cite") {
                    for inline in &mut block.content {
                        if let Inline::Text(run) = inline {
                            run.style.italic = true;
                            run.style.citation = true;
                        }
                    }
                }
                Some(block)
            }
            Some(block) => {
                self.blocks.push(block);
                None
            }
            None => None,
        });
        let semantic_blockquote = container
            .tag_name()
            .name()
            .eq_ignore_ascii_case("blockquote");
        let mut body = parsed
            .into_iter()
            .filter_map(|block| match block {
                Block::Text(mut block) => {
                    if block.kind != TextBlockKind::Preformatted {
                        block.kind = TextBlockKind::Blockquote;
                    }
                    if semantic_blockquote {
                        apply_default_blockquote_margin(&mut block.style);
                    }
                    Some(block)
                }
                block => {
                    self.blocks.push(block);
                    None
                }
            })
            .collect::<Vec<_>>();
        if body.is_empty() {
            return Ok(());
        }
        for index in stanza_break_after {
            if let Some(block) = body.get_mut(*index) {
                block.style.hard_break_after = true;
            }
        }
        let source = quote_source_range(&body, attribution.as_ref());
        self.blocks.push(Block::Quote(QuoteBlock {
            body: std::mem::take(&mut body),
            attribution,
            source,
        }));
        Ok(())
    }

    fn paragraph_list_depth(&mut self, style: BlockStyle) -> u8 {
        const INDENT_TOLERANCE: f32 = 4.0;
        const FRACTION_REFERENCE_WIDTH: f32 = 1_000.0;

        let indent = style
            .margin_start_fraction
            .mul_add(FRACTION_REFERENCE_WIDTH, style.margin_start);
        let Some(previous) = self.paragraph_list_indents.last().copied() else {
            self.paragraph_list_indents.push(indent);
            return 0;
        };

        if indent > previous + INDENT_TOLERANCE {
            self.paragraph_list_indents.push(indent);
        } else if let Some(level) = self
            .paragraph_list_indents
            .iter()
            .rposition(|known| (indent - *known).abs() <= INDENT_TOLERANCE)
        {
            self.paragraph_list_indents.truncate(level + 1);
        } else if let Some(parent) = self
            .paragraph_list_indents
            .iter()
            .rposition(|known| *known < indent)
        {
            self.paragraph_list_indents.truncate(parent + 1);
            self.paragraph_list_indents.push(indent);
        } else {
            self.paragraph_list_indents.clear();
            self.paragraph_list_indents.push(indent);
        }

        u8::try_from(self.paragraph_list_indents.len().saturating_sub(1)).unwrap_or(u8::MAX)
    }

    fn parse_list(
        &mut self,
        list: Node<'_, '_>,
        ordered: bool,
        depth: u8,
    ) -> Result<(), HtmlError> {
        let properties = self.styles.cascaded_properties(list);
        let mut ordinal = attribute_local(list, "start").and_then(|s| s.parse::<u32>().ok())
            .or_else(|| properties.get("counter-reset").and_then(|s| s.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()).map(|n| n.saturating_add(1)))
            .unwrap_or(1);
        let marker_format = self.styles.list_marker_format(list);
        for item in list
            .children()
            .filter(|node| node.is_element() && node.tag_name().name().eq_ignore_ascii_case("li"))
        {
            self.queue_node_anchors(item);
            if let Some(value) = attribute_local(item, "value").and_then(|s| s.parse::<u32>().ok()) { ordinal = value; }
            // A list can contain individual endnotes. Preserve each item's
            // definition boundary (and all its paragraphs) instead of flattening
            // it into ordinary list text inside one chapter-sized note section.
            if is_semantic_footnote_definition(item)
                || (!self.inside_note_definition
                    && note_entry_starts_at(item, &self.footnote_links, false))
            {
                self.parse_footnote_definition(item)?;
                ordinal = ordinal.saturating_add(1);
                continue;
            }
            let mut style = self.styles.block_style(item, BlockStyle::default());
            style.list_marker_format = marker_format;
            style.list_group = list
                .ancestors()
                .filter(|node| node.is_element() && matches!(node.tag_name().name(), "ul" | "ol" | "dl"))
                .last()
                .map(|node| node.range().start as u64);
            style.indent = 0.0;
            style.authored_list_marker = self.inferred_lists.get(&item.id()).map(|i| i.prefix_chars);
            style.margin_start = style.margin_start.max(24.0 * (f32::from(depth) + 1.0));
            self.push_structured_item(
                item,
                TextBlockKind::ListItem {
                    ordered,
                    ordinal,
                    depth,
                    marker_visible: true,
                },
                style,
            )?;
            self.parse_nested_structured_containers(item, depth.saturating_add(1))?;
            ordinal = ordinal.saturating_add(1);
        }
        Ok(())
    }

    fn parse_definition_list(&mut self, list: Node<'_, '_>, depth: u8) -> Result<(), HtmlError> {
        for entry in list.children().filter(Node::is_element) {
            match entry.tag_name().name().to_ascii_lowercase().as_str() {
                "dt" => self.parse_definition_entry(entry, true, depth)?,
                "dd" => self.parse_definition_entry(entry, false, depth)?,
                "div" => self.parse_definition_list(entry, depth)?,
                _ => self.parse_node(entry)?,
            }
        }
        Ok(())
    }

    fn parse_definition_entry(
        &mut self,
        entry: Node<'_, '_>,
        term: bool,
        depth: u8,
    ) -> Result<(), HtmlError> {
        self.queue_node_anchors(entry);
        let mut style = self.styles.block_style(entry, BlockStyle::default());
        style.list_group = entry.ancestors().filter(|n| n.is_element()
            && matches!(n.tag_name().name(), "dl" | "ul" | "ol"))
            .last().map(|n| n.range().start as u64);
        style.indent = 0.0;
        let semantic_indent = 24.0 * (f32::from(depth) + if term { 0.0 } else { 1.0 });
        style.margin_start = style.margin_start.max(semantic_indent);
        let kind = if term {
            TextBlockKind::DefinitionTerm { depth }
        } else {
            TextBlockKind::DefinitionDescription { depth }
        };
        self.push_structured_item(entry, kind, style)?;
        self.parse_nested_structured_containers(entry, depth.saturating_add(1))
    }

    fn parse_nested_structured_containers(
        &mut self,
        parent: Node<'_, '_>,
        depth: u8,
    ) -> Result<(), HtmlError> {
        for nested in parent
            .descendants().skip(1)
            .filter(|child| is_structured_container(*child)
                && !child.ancestors().skip(1).take_while(|n| *n != parent).any(is_structured_container))
        {
            self.queue_node_anchors(nested);
            match nested.tag_name().name().to_ascii_lowercase().as_str() {
                "ol" => self.parse_list(nested, true, depth)?,
                "ul" => self.parse_list(nested, false, depth)?,
                "dl" => self.parse_definition_list(nested, depth)?,
                _ => unreachable!("filtered structured container"),
            }
        }
        Ok(())
    }

    fn push_structured_item(
        &mut self,
        node: Node<'_, '_>,
        kind: TextBlockKind,
        mut style: BlockStyle,
    ) -> Result<(), HtmlError> {
        for descendant in node.descendants().skip(1).filter(Node::is_element) {
            if !has_nested_structured_container_ancestor(descendant, node) {
                self.queue_node_anchors(descendant);
            }
        }

        let text_style = self.styles.text_style_for_block(node, kind);
        let inline_images = node_has_visible_text(node);
        let mut collector = InlineCollector::new(false);
        for child in node.children() {
            if is_structured_container(child) {
                continue;
            }
            collect_inline_node_with_block_boundaries(
                child,
                text_style,
                None,
                &InlineParseContext::new(&self.section_href, &self.styles, &self.footnote_links)
                    .with_inline_images(inline_images)
                    .with_hidden_content(self.inside_hidden_content || self.inside_note_definition)
                    .without_nested_lists(),
                &mut collector,
                true,
            );
        }
        collector.finish();
        if let Some(count) = style.authored_list_marker {
            style.authored_list_marker = Some(paragraph_lists::prefix_length(&collector.content, count));
        }
        let has_text = !collector.content.is_empty();
        self.push_collected_text_block(kind, style.clone(), collector);

        let images = node
            .descendants()
            .filter(|descendant| {
                descendant != &node
                    && descendant.is_element()
                    && matches!(
                        descendant.tag_name().name().to_ascii_lowercase().as_str(),
                        "img" | "image"
                    )
                    && !has_nested_structured_container_ancestor(*descendant, node)
                    && !image_is_footnote_reference(*descendant, &self.footnote_links)
                    && (!inline_images || self.styles.image_establishes_block_layout(*descendant))
            })
            .collect::<Vec<_>>();
        let image_count = images.len();
        let mut text_index = self.blocks.len().saturating_sub(1);
        let leading_end = node
            .descendants()
            .find(|n| n.is_text() && n.text().is_some_and(|text| !text.trim().is_empty()))
            .map(|n| n.range().start);
        for (index, image) in images.into_iter().enumerate() {
            let container_style = (!has_text).then_some((
                if index == 0 { style.margin_before } else { 0.0 },
                if index + 1 == image_count {
                    style.margin_after
                } else {
                    0.0
                },
            ));
            let before = self.blocks.len();
            self.push_image(image, container_style, false)?;
            if has_text
                && self.blocks.len() > before
                && leading_end.is_some_and(|end| image.range().start < end)
                && matches!(self.blocks.last(), Some(Block::Image(img)) if img.style.float_right.is_some())
            {
                // A leading float belongs beside its own paragraph. Preserve the
                // stable anchors allocated by the normal text and image paths.
                self.blocks[text_index..].rotate_right(1);
                text_index += 1;
            }
        }
        Ok(())
    }

    fn parse_table(&mut self, table: Node<'_, '_>) {
        let table_node = self.allocate_node();
        let table_source = self.source_range(&table_node, 0);
        self.bind_pending_anchors(&table_source.start);
        let mut before = Vec::new();
        let mut after = Vec::new();
        for caption in table.children().filter(|node| node.has_tag_name("caption")) {
            let texts = self.parse_table_annotation(caption, false);
            if caption
                .ancestors()
                .filter(Node::is_element)
                .find_map(|node| {
                    self.styles
                        .cascaded_properties(node)
                        .get("caption-side")
                        .cloned()
                })
                .as_deref()
                .is_some_and(|side| side.eq_ignore_ascii_case("bottom"))
            {
                after.extend(texts);
            } else {
                before.extend(texts);
            }
        }
        let mut rows = Vec::new();
        for row in table.descendants().filter(|node| {
            node.is_element()
                && node.tag_name().name().eq_ignore_ascii_case("tr")
                && node.ancestors().skip(1).find(|ancestor| {
                    ancestor.is_element()
                        && ancestor.tag_name().name().eq_ignore_ascii_case("table")
                }) == Some(table)
        }) {
            let mut cells = Vec::new();
            let in_thead = row.ancestors().take_while(|node| *node != table)
                .any(|node| node.has_tag_name("thead"));
            for cell in row.children().filter(|node| {
                node.is_element()
                    && matches!(
                        node.tag_name().name().to_ascii_lowercase().as_str(),
                        "td" | "th"
                    )
            }) {
                self.queue_node_anchors(cell);
                self.queue_descendant_anchors(cell);
                let header = cell.tag_name().name().eq_ignore_ascii_case("th");
                let mut style = self.styles.block_style(cell, BlockStyle::default());
                style.keep_table_alignment = in_thead
                    || attribute_local(cell, "role").is_some_and(|role| {
                        role.split_ascii_whitespace().any(|role| {
                            matches!(role, "rowheader" | "columnheader")
                        })
                    });
                style.indent = 0.0;
                style.margin_before = 0.0;
                style.margin_after = 0.0;
                style.line_height = style.line_height.clamp(1.0, 1.5);
                let mut text_style = self
                    .styles
                    .text_style_for_block(cell, TextBlockKind::Paragraph);
                if header {
                    text_style.bold = true;
                }
                let mut collector = InlineCollector::new(false);
                collect_table_cell_inline(
                    cell,
                    text_style,
                    None,
                    &InlineParseContext::new(
                        &self.section_href,
                        &self.styles,
                        &self.footnote_links,
                    )
                    .with_table_cell_images()
                    .with_hidden_content(self.inside_hidden_content || self.inside_note_definition)
                    .with_math_delimiters(self.enable_math_delimiters),
                    &mut collector,
                );
                collector.finish();
                let text_len = collector
                    .content
                    .iter()
                    .map(|inline| match inline {
                        Inline::Text(run) => run.text.chars().count() as u64,
                        Inline::Ruby(run) => {
                            run.base.iter().map(|r| r.text.chars().count() as u64).sum()
                        }
                        Inline::Math(_) => 0,
                        Inline::Image(_) => 0,
                        Inline::Break => 1,
                    })
                    .sum();
                let node_id = self.allocate_node();
                let source = self.source_range(&node_id, text_len);
                self.fixed_text.record(&collector, &source);
                self.bind_pending_anchors(&source.start);
                let authored_alignment = self.styles.table_cell_alignment(cell);
                style.authored_alignment = authored_alignment;
                if let Some(align) = authored_alignment {
                    style.align = align;
                } else if style.align == TextAlignment::Justify {
                    style.align = TextAlignment::Start;
                }
                cells.push(TableCell {
                    text: TextBlock {
                        kind: TextBlockKind::Paragraph,
                        content: collector.content,
                        style,
                        source: Some(source),
                    },
                    authored_alignment,
                    column_span: table_span(cell, "colspan"),
                    row_span: table_span(cell, "rowspan"),
                    header,
                });
            }
            if !cells.is_empty() {
                rows.push(TableRow { cells });
            }
        }
        if !rows.is_empty() {
            self.mark_table_title_row(table, &mut rows);
            self.blocks.push(Block::Table(TableBlock { visualization: None,
                before,
                after,
                rows,
                source: Some(table_source),
            }));
        } else {
            self.blocks
                .extend(before.into_iter().chain(after).map(Block::Text));
        }
    }

    fn parse_figure(&mut self, figure: Node<'_, '_>) -> Result<(), HtmlError> {
        // EPUBs commonly use ordinary paragraphs/divs inside an explicit
        // figure. Its structure already establishes the caption relationship.
        let caption_container = |node: Node<'_, '_>| {
            node.has_tag_name("figcaption")
                || (matches!(node.tag_name().name(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
                    && !self.heading_fragments.contains(node_fragment(node).unwrap_or(""))
                    && starts_with_numbered_caption_label(&node_text(node))
                    && has_descendant_image(figure))
                || (matches!(node.tag_name().name(), "p" | "div")
                    && node_has_visible_text(node)
                    && !has_descendant_image(node)
                    && !node
                        .descendants()
                        .skip(1)
                        .any(|n| n.has_tag_name("table") || n.has_tag_name("figure")))
        };
        let caption_nodes = figure
            .descendants()
            .skip(1)
            .filter(|node| {
                node.is_element()
                    && caption_container(*node)
                    && !has_named_ancestor(*node, figure, "figure")
                    && !node
                        .ancestors()
                        .skip(1)
                        .take_while(|n| *n != figure)
                        .any(caption_container)
            })
            .collect::<Vec<_>>();
        let image_nodes = figure
            .descendants()
            .skip(1)
            .filter(|node| {
                node.is_element()
                    && matches!(
                        node.tag_name().name().to_ascii_lowercase().as_str(),
                        "img" | "image"
                    )
                    && !has_named_ancestor(*node, figure, "figure")
                    && !has_named_ancestor(*node, figure, "figcaption")
            })
            .collect::<Vec<_>>();
        let unsupported_caption = caption_nodes.iter().any(|caption| {
            caption.descendants().skip(1).any(|node| {
                node.is_element()
                    && match node.tag_name().name().to_ascii_lowercase().as_str() {
                        "img" => {
                            !node_has_visible_text(*caption)
                                || self.styles.image_establishes_block_layout(node)
                        }
                        "figure" | "image" | "table" => true,
                        _ => false,
                    }
            })
        });
        let unclaimed_text = figure.descendants().any(|node| {
            node.is_text()
                && node.text().is_some_and(|t| !t.trim().is_empty())
                && !node
                    .ancestors()
                    .any(|parent| caption_nodes.contains(&parent))
        });
        if image_nodes.is_empty() || unsupported_caption || unclaimed_text {
            return self.parse_structured_figure(figure);
        }

        let figure_node = self.allocate_node();
        let figure_source = self.source_range(&figure_node, 0);
        self.bind_pending_anchors(&figure_source.start);
        let mut caption_position = figure
            .descendants()
            .skip(1)
            .find_map(|node| {
                if !node.is_element() || has_named_ancestor(node, figure, "figure") {
                    return None;
                }
                if caption_nodes.contains(&node) {
                    return Some(CaptionPosition::Before);
                }
                match node.tag_name().name().to_ascii_lowercase().as_str() {
                    "figcaption" => Some(CaptionPosition::Before),
                    "img" | "image" => Some(CaptionPosition::After),
                    _ => None,
                }
            })
            .unwrap_or_default();

        let first_image_position = image_nodes.first().map(|n| n.range().start).unwrap_or(0);
        let mut images = Vec::with_capacity(image_nodes.len());
        for image in image_nodes {
            self.queue_node_anchors(image);
            self.queue_descendant_anchors(image);
            let source = images.is_empty().then(|| figure_source.clone());
            if let Some(image) = self.image_block(image, None, source)? {
                images.push(image);
            }
        }
        if images.is_empty() {
            return Ok(());
        }

        let mut captions = Vec::new();
        let has_numbered_title = caption_nodes.iter().any(|node| structured_figures::numbered_caption_text(&node_text(*node)));
        for caption in caption_nodes {
            if caption_position == CaptionPosition::Before && caption.range().start > first_image_position {
                caption_position = CaptionPosition::Split(captions.len());
            }
            self.queue_node_anchors(caption);
            let explicit_title = caption.has_tag_name("figcaption") || has_caption_semantic_attribute(caption);
            let block_start = self.blocks.len();
            self.parse_block_container(caption)?;
            for block in self.blocks.drain(block_start..) {
                if let Block::Text(mut caption) = block {
                    caption.kind = structured_figures::annotation_kind(&caption);
                    let value: String = caption.content.iter().flat_map(Inline::text_runs).map(|run|run.text.as_str()).collect();
                    if has_numbered_title && !explicit_title && caption.kind == TextBlockKind::Caption
                        && !structured_figures::numbered_caption_text(&value) {
                        caption.kind = TextBlockKind::QuoteAttribution;
                        caption.style.authored_alignment = Some(TextAlignment::Start);
                    }
                    captions.push(caption);
                }
            }
        }
        self.blocks.push(Block::Figure(FigureBlock {
            body: Vec::new(),
            images,
            captions,
            caption_position,
            style: self.styles.block_style(figure, BlockStyle::default()),
            source: Some(figure_source),
        }));
        Ok(())
    }

    fn push_text_block(
        &mut self,
        node: Node<'_, '_>,
        kind: TextBlockKind,
        mut style: BlockStyle,
    ) -> Result<(), HtmlError> {
        let node_id = self.allocate_node();
        self.queue_descendant_anchors(node);
        if let Some(alignment) = self.styles.sole_content_block_alignment(node) {
            style.align = alignment;
            style.authored_alignment = Some(alignment);
        }
        // HTML images are inline replaced elements by default. Keep them in the
        // authored text flow whenever this container also carries prose; an
        // image-only paragraph remains a semantic block even when the resource
        // itself is only a few pixels high (a common display-equation pattern).
        let inherited_link = nested_media::ancestor_link(node, &self.section_href);
        let inline_images = node_has_visible_text(node);
        let mut collector = InlineCollector::new(matches!(kind, TextBlockKind::Preformatted));
        let inline_context = InlineParseContext::new(&self.section_href, &self.styles, &self.footnote_links)
            .with_inline_images(inline_images)
            .with_hidden_content(self.inside_hidden_content || self.inside_note_definition)
            .with_math_delimiters(self.enable_math_delimiters);
        if is_math_element(node) {
            collect_inline_node_with_block_boundaries(
                node,
                self.styles.text_style_for_block(node, kind),
                inherited_link.as_ref(),
                &inline_context,
                &mut collector,
                false,
            );
        } else {
            collect_inline(
                node,
                self.styles.text_style_for_block(node, kind),
                inherited_link.as_ref(),
                &inline_context,
                &mut collector,
            );
        }
        collector.finish();
        if kind == TextBlockKind::Paragraph {
            self.styles.apply_first_letter(node, &mut collector.content);
            style.right_equation_number = collector.content.iter().any(|i| matches!(i, Inline::Image(_)))
                && node.descendants().skip(1).filter(Node::is_element).any(|element| {
                    element.text().is_some_and(is_equation_label)
                        && self.styles.cascaded_properties(element).get("float").is_some_and(|value| value == "right")
                });
        }
        if let Some(marker_chars) = style.authored_list_marker {
            style.authored_list_marker = Some(paragraph_lists::prefix_length(
                &collector.content,
                marker_chars,
            ));
        }
        if node.tag_name().name().eq_ignore_ascii_case("p")
            && matches!(kind, TextBlockKind::ListItem { .. })
            && style.authored_list_marker.is_none()
        {
            strip_authored_list_marker(&mut collector.content);
        }
        let text_len = collector
            .content
            .iter()
            .map(|inline| match inline {
                Inline::Text(run) => run.text.chars().count() as u64,
                Inline::Ruby(run) => run.base.iter().map(|r| r.text.chars().count() as u64).sum(),
                Inline::Math(_) => 0,
                Inline::Image(_) => 0,
                Inline::Break => 1,
            })
            .sum();
        if !collector.content.is_empty() {
            let source = self.source_range(&node_id, text_len);
            self.fixed_text.record(&collector, &source);
            self.bind_pending_anchors(&source.start);
            for (fragment, offset) in &collector.page_positions {
                if let Some(anchor) = self.anchors.iter_mut().find(|anchor| &anchor.fragment == fragment) {
                    anchor.source.text_offset = (*offset).min(text_len);
                }
            }
            self.blocks.push(Block::Text(TextBlock {
                kind,
                content: collector.content,
                style: style.clone(),
                source: Some(source),
            }));
        }

        let images = node
            .descendants()
            .filter(|descendant| {
                descendant != &node
                    && descendant.is_element()
                    && matches!(
                        descendant.tag_name().name().to_ascii_lowercase().as_str(),
                        "img" | "image"
                    )
                    && !image_is_footnote_reference(*descendant, &self.footnote_links)
                    && (!inline_images || self.styles.image_establishes_block_layout(*descendant))
            })
            .collect::<Vec<_>>();
        let image_count = images.len();
        let mut text_index = self.blocks.len().saturating_sub(1);
        let leading_end = node
            .descendants()
            .find(|n| n.is_text() && n.text().is_some_and(|text| !text.trim().is_empty()))
            .map(|n| n.range().start);
        for (index, image) in images.into_iter().enumerate() {
            let container_style = (text_len == 0).then_some((
                if index == 0 { style.margin_before } else { 0.0 },
                if index + 1 == image_count {
                    style.margin_after
                } else {
                    0.0
                },
            ));
            let before = self.blocks.len();
            self.push_image(image, container_style, text_len == 0 && image_count == 1)?;
            if text_len != 0
                && self.blocks.len() > before
                && leading_end.is_some_and(|end| image.range().start < end)
                && matches!(self.blocks.last(), Some(Block::Image(img)) if img.style.float_right.is_some())
            {
                // A leading float belongs beside its own paragraph. Preserve the
                // stable anchors allocated by the normal text and image paths.
                self.blocks[text_index..].rotate_right(1);
                text_index += 1;
            }
        }
        Ok(())
    }

    fn push_collected_text_block(
        &mut self,
        kind: TextBlockKind,
        style: BlockStyle,
        mut collector: InlineCollector,
    ) {
        collector.finish();
        let text_len = collector
            .content
            .iter()
            .map(|inline| match inline {
                Inline::Text(run) => run.text.chars().count() as u64,
                Inline::Ruby(run) => run.base.iter().map(|r| r.text.chars().count() as u64).sum(),
                Inline::Math(_) => 0,
                Inline::Image(_) => 0,
                Inline::Break => 1,
            })
            .sum();
        if collector.content.is_empty() {
            return;
        }
        let node_id = self.allocate_node();
        let source = self.source_range(&node_id, text_len);
        self.fixed_text.record(&collector, &source);
        self.bind_pending_anchors(&source.start);
        for (fragment, offset) in &collector.page_positions {
            if let Some(anchor) = self.anchors.iter_mut().find(|anchor| &anchor.fragment == fragment) {
                anchor.source.text_offset = (*offset).min(text_len);
            }
        }
        self.blocks.push(Block::Text(TextBlock {
            kind,
            content: collector.content,
            style,
            source: Some(source),
        }));
    }

    fn push_image(
        &mut self,
        node: Node<'_, '_>,
        container_style: Option<(f32, f32)>,
        allow_separator: bool,
    ) -> Result<(), HtmlError> {
        if let Some(image) = self.image_block(node, container_style, None)? {
            let generic_alt = image.alt.trim();
            let generic_alt = generic_alt.is_empty()
                || generic_alt.eq_ignore_ascii_case("image")
                || generic_alt.eq_ignore_ascii_case("ornament")
                || generic_alt.eq_ignore_ascii_case("separator")
                || generic_alt.eq_ignore_ascii_case("divider");
            if allow_separator
                && !self.inside_quote
                && generic_alt
                && !node.ancestors().any(|ancestor| {
                    ancestor.is_element()
                        && ancestor.tag_name().name().eq_ignore_ascii_case("a")
                        && attribute_local(ancestor, "href").is_some()
                })
                && (self.is_decorative_separator_image)(&image.href)
            {
                self.blocks
                    .push(Block::Separator(SeparatorBlock::ornament(image)));
            } else {
                self.blocks.push(Block::Image(image));
            }
        } else if let Some(alt) = attribute_local(node, "alt").filter(|s| !s.trim().is_empty())
            && !self.styles.visually_hidden(node)
        {
            let mut collector = InlineCollector::new(false);
            collector.push_text(alt, TextStyle::default(), None);
            self.push_collected_text_block(
                TextBlockKind::Paragraph,
                BlockStyle::default(),
                collector,
            );
        }
        Ok(())
    }

    fn image_block(
        &mut self,
        node: Node<'_, '_>,
        container_style: Option<(f32, f32)>,
        source: Option<SourceRange>,
    ) -> Result<Option<ImageBlock>, HtmlError> {
        let Some(src) = image_sources::source(node)
        else {
            return Ok(None);
        };
        let Some(href) = self.styles.image_url(&self.section_href, src) else {
            return Ok(None);
        };
        let source = source.unwrap_or_else(|| {
            let node_id = self.allocate_node();
            self.source_range(&node_id, 0)
        });
        self.bind_pending_anchors(&source.start);
        if !self.inside_hidden_content && !self.inside_note_definition && self.styles.visually_hidden(node) {
            return Ok(None);
        }
        let mut style = self.styles.image_style(node);
        let geometry = self.image_geometry(node);
        style.container_width = (geometry.width != rebook_publication::ImageContainerWidth { fraction: Some(1.0), pixels: None }).then_some(geometry.width);
        style.container_height = geometry.height;
        style.clip_width = geometry.clip_width;
        style.clip_height = geometry.clip_height;
        if let Some((margin_before, margin_after)) = container_style {
            style.margin_before = style.margin_before.max(margin_before);
            style.margin_after = style.margin_after.max(margin_after);
        }
        Ok(Some(ImageBlock {
            decoration: self
                .styles
                .block_style(node, BlockStyle::default())
                .decoration,
            ocr_text: None,
            formula_image: false,
            formula: None,
            href,
            alt: attribute_local(node, "alt").unwrap_or_default().to_owned(),
            style,
            source: Some(source),
            text_layer: None,
        }))
    }

    fn queue_descendant_anchors(&mut self, node: Node<'_, '_>) {
        for descendant in node.descendants().skip(1).filter(Node::is_element) {
            self.queue_node_anchors(descendant);
        }
    }

    fn queue_node_anchors(&mut self, node: Node<'_, '_>) {
        if page_markers::is_marker(node) && attribute_local(node, "id").is_none() {
            let fragment = page_markers::fragment(node);
            if self.seen_anchors.insert(fragment.clone()) { self.pending_anchors.push(fragment); }
        }
        for fragment in [attribute_local(node, "id"), attribute_local(node, "name")]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|fragment| !fragment.is_empty())
        {
            if self.seen_anchors.insert(fragment.to_owned()) {
                self.pending_anchors.push(fragment.to_owned());
            }
        }
    }

    fn bind_pending_anchors(&mut self, source: &SourceAnchor) {
        self.anchors.extend(
            self.pending_anchors
                .drain(..)
                .map(|fragment| SectionAnchor {
                    page_label: None,
                    fragment,
                    source: source.clone(),
                }),
        );
    }

    fn allocate_node(&mut self) -> String {
        let id = format!("n{}", self.next_node);
        self.next_node = self.next_node.saturating_add(1);
        id
    }

    fn source_range(&self, node: &str, text_len: u64) -> SourceRange {
        SourceRange {
            start: SourceAnchor {
                spine: self.section_id.clone(),
                node: node.to_owned(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: self.section_id.clone(),
                node: node.to_owned(),
                text_offset: text_len,
            },
        }
    }
}

fn mark_block_as_footnote_definition(block: &mut Block) {
    let mark = |text: &mut TextBlock| text.kind = TextBlockKind::FootnoteDefinition;
    match block {
        Block::Text(text) => mark(text),
        Block::Quote(quote) => {
            quote.body.iter_mut().for_each(mark);
            quote.attribution.iter_mut().for_each(mark);
        }
        Block::Table(table) => table.text_blocks_mut().for_each(mark),
        Block::Figure(figure) => figure.text_blocks_mut().for_each(mark),
        Block::Note(note) => note
            .blocks
            .iter_mut()
            .for_each(mark_block_as_footnote_definition),
        Block::Image(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => {}
    }
}

fn combined_block_source(blocks: &[Block]) -> Option<SourceRange> {
    let first = blocks.iter().find_map(block_source_range)?.start.clone();
    let last = blocks
        .iter()
        .rev()
        .find_map(block_source_range)?
        .end
        .clone();
    Some(SourceRange {
        start: first,
        end: last,
    })
}

fn block_source_range(block: &Block) -> Option<&SourceRange> {
    match block {
        Block::Text(text) => text.source.as_ref(),
        Block::Quote(quote) => quote.source.as_ref(),
        Block::Table(table) => table.source.as_ref(),
        Block::Image(image) => image.source.as_ref(),
        Block::Figure(figure) => figure.source.as_ref(),
        Block::Note(note) => note.source.as_ref(),
        Block::Separator(_) | Block::LineBreak | Block::PageBreak => None,
    }
}

use media_semantics::inferred_figure_caption_sibling;

fn is_captionable_image_container(
    node: Node<'_, '_>,
    footnote_links: &HashMap<usize, LinkRole>,
) -> bool {
    if !node.is_element()
        || node
            .descendants()
            .filter(Node::is_text)
            .filter_map(|text| text.text())
            .any(|text| !text.trim().is_empty())
    {
        return false;
    }

    let images = node
        .descendants()
        .filter(|descendant| {
            descendant.is_element()
                && matches!(
                    descendant.tag_name().name().to_ascii_lowercase().as_str(),
                    "img" | "image"
                )
        })
        .collect::<Vec<_>>();
    !images.is_empty()
        && images
            .iter()
            .all(|image| !image_is_footnote_reference(*image, footnote_links))
        && !node.descendants().skip(1).any(|descendant| {
            descendant.is_element()
                && matches!(
                    descendant.tag_name().name().to_ascii_lowercase().as_str(),
                    "figcaption" | "table"
                )
        })
}

fn is_inferred_figure_caption(node: Node<'_, '_>, styles: &StyleSheet) -> bool {
    if !node.is_element()
        || !matches!(
            node.tag_name().name().to_ascii_lowercase().as_str(),
            "p" | "div"
        )
        || node.descendants().skip(1).any(|descendant| {
            descendant.is_element()
                && match descendant.tag_name().name().to_ascii_lowercase().as_str() {
                    "img" => styles.image_establishes_block_layout(descendant),
                    "div" | "figure" | "figcaption" | "image" | "table" => true,
                    _ => false,
                }
        })
    {
        return false;
    }

    let text = node_text(node);
    !text.trim().is_empty()
        && (has_caption_semantic_attribute(node) || starts_with_numbered_caption_label(&text))
}

fn has_caption_semantic_attribute(node: Node<'_, '_>) -> bool {
    [attribute_local(node, "type"), attribute_local(node, "role")]
        .into_iter()
        .flatten()
        .flat_map(str::split_whitespace)
        .map(|token| {
            token
                .chars()
                .filter(|character| !matches!(character, '-' | '_'))
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .any(|token| {
            matches!(
                token.as_str(),
                "caption"
                    | "captions"
                    | "fcaption"
                    | "figcaption"
                    | "figurecaption"
                    | "doccaption"
                    | "legend"
                    | "finure"
                    | "tushuo"
            )
        })
}

fn starts_with_numbered_caption_label(text: &str) -> bool {
    caption_label_rest(text).is_some_and(starts_with_caption_identifier)
}

fn caption_label_rest(text: &str) -> Option<&str> {
    let text = text.trim_start_matches(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                '▲' | '△' | '◆' | '◇' | '■' | '□' | '●' | '○' | '※'
            )
    });

    for label in ["图片", "图表", "插图", "图版", "表格", "图", "表"] {
        if let Some(rest) = text.strip_prefix(label) {
            return Some(rest.trim_start());
        }
    }

    let lower = text.to_ascii_lowercase();
    for label in [
        "illustration",
        "figure",
        "table",
        "plate",
        "chart",
        "exhibit",
        "fig",
    ] {
        if lower.starts_with(label) {
            let mut rest = &text[label.len()..];
            if label == "fig" {
                rest = rest.strip_prefix('.').unwrap_or(rest);
            }
            return Some(rest.trim_start());
        }
    }
    None
}

fn starts_with_caption_identifier(text: &str) -> bool {
    text.chars().next().is_some_and(caption_identifier_start)
}

fn caption_identifier_start(character: char) -> bool {
    character.is_ascii_digit()
        || character.is_ascii_uppercase()
        || matches!(
            character,
            '一' | '二'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '零'
                | '〇'
        )
}

fn is_note_section_heading(node: Node<'_, '_>) -> bool {
    let name = node.tag_name().name().to_ascii_lowercase();
    matches!(name.as_str(), "h1" | "h2" | "h3" | "p") && is_note_section_label(&node_text(node))
}

fn node_text(node: Node<'_, '_>) -> String {
    node.descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .collect()
}

fn starts_with_attribution_marker(node: Node<'_, '_>) -> bool {
    let text = node_text(node);
    let text = text.trim_start();
    matches!(text.chars().next(), Some('—' | '–' | '―')) || text.starts_with("--")
}

fn first_visible_text_has_attribution_markup(node: Node<'_, '_>) -> bool {
    let Some(first_text) = node.descendants().find(|descendant| {
        descendant.is_text()
            && descendant
                .text()
                .is_some_and(|text| !text.trim().is_empty())
    }) else {
        return false;
    };
    first_text
        .ancestors()
        .take_while(|ancestor| *ancestor != node)
        .filter(Node::is_element)
        .any(|ancestor| {
            matches!(
                ancestor.tag_name().name().to_ascii_lowercase().as_str(),
                "cite" | "em" | "i"
            )
        })
}

fn is_note_section_label(label: &str) -> bool {
    let label = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches([':', '：'])
        .to_owned();
    matches!(
        label.to_ascii_lowercase().as_str(),
        "note"
            | "notes"
            | "endnote"
            | "endnotes"
            | "footnote"
            | "footnotes"
            | "注释"
            | "注解"
            | "尾注"
            | "本章注"
            | "章节注释"
            | "作者附注"
    )
}

fn note_section_extends_to_container_end(heading: Node<'_, '_>, suffix: &[Node<'_, '_>]) -> bool {
    let level = heading
        .tag_name()
        .name()
        .get(1..)
        .and_then(|value| value.parse::<u8>().ok())
        .unwrap_or(1);
    let has_content = suffix.iter().any(|node| {
        node.is_element()
            || (node.is_text() && node.text().is_some_and(|text| !text.trim().is_empty()))
    });
    has_content
        && !suffix.iter().any(|node| {
            node.is_element()
                && node
                    .tag_name()
                    .name()
                    .to_ascii_lowercase()
                    .strip_prefix('h')
                    .and_then(|value| value.parse::<u8>().ok())
                    .is_some_and(|candidate| candidate <= level)
        })
}

fn note_section_starts_at(
    heading: Node<'_, '_>,
    suffix: &[Node<'_, '_>],
    footnote_links: &HashMap<usize, LinkRole>,
) -> bool {
    is_note_section_heading(heading)
        && note_section_extends_to_container_end(heading, suffix)
        && suffix
            .iter()
            .copied()
            .any(|node| node.is_element() && note_entry_starts_at(node, footnote_links, true))
}

fn is_note_subsection_heading(node: Node<'_, '_>) -> bool {
    let name = node.tag_name().name().to_ascii_lowercase();
    name.strip_prefix('h')
        .and_then(|value| value.parse::<u8>().ok())
        .is_some_and(|level| (1..=6).contains(&level))
}

fn note_entry_starts_at(
    node: Node<'_, '_>,
    footnote_links: &HashMap<usize, LinkRole>,
    confirmed_note_section: bool,
) -> bool {
    node.descendants()
        .filter(|candidate| {
            candidate.is_element()
                && candidate.tag_name().name().eq_ignore_ascii_case("a")
                && !link_has_preceding_block_text(*candidate)
                && link_is_scoped_to_note_entry_node(node, *candidate)
        })
        .any(|anchor| {
            if footnote_links.get(&anchor.range().start) == Some(&LinkRole::FootnoteBacklink) {
                return true;
            }
            if !confirmed_note_section
                || !anchor
                    .ancestors()
                    .take_while(|ancestor| *ancestor != node.parent().unwrap_or(node))
                    .any(|ancestor| node_fragment(ancestor).is_some())
                || !attribute_local(anchor, "href").is_some_and(|href| href.contains('#'))
            {
                return false;
            }
            let marker = anchor
                .descendants()
                .filter(Node::is_text)
                .filter_map(|text| text.text())
                .collect::<String>();
            normalize_footnote_marker(&marker).is_some()
        })
}

fn link_is_scoped_to_note_entry_node(node: Node<'_, '_>, link: Node<'_, '_>) -> bool {
    // A common endnote layout is one row: a marker cell followed by its text.
    // Keep the full table as one entry, including IDs on the marker's paragraph.
    if node.has_tag_name("table") {
        let rows = node
            .descendants()
            .filter(|candidate| candidate.has_tag_name("tr"))
            .collect::<Vec<_>>();
        if let [row] = rows.as_slice() {
            let cells = row
                .children()
                .filter(|cell| cell.has_tag_name("td") || cell.has_tag_name("th"))
                .collect::<Vec<_>>();
            if let [marker, body] = cells.as_slice() {
                return marker.descendants().any(|descendant| descendant == link)
                    && node_text(*marker).trim() == node_text(link).trim()
                    && !node_text(*body).trim().is_empty();
            }
        }
    }
    let closest_block = link.ancestors().skip(1).find(|ancestor| {
        ancestor.is_element()
            && is_block_boundary(ancestor.tag_name().name().to_ascii_lowercase().as_str())
    });
    if closest_block == Some(node) {
        return true;
    }
    node_fragment(node).is_some()
        && !node
            .descendants()
            .take_while(|descendant| descendant.range().start < link.range().start)
            .filter(Node::is_text)
            .filter_map(|text| text.text())
            .any(|text| !text.trim().is_empty())
}

fn is_implicit_note_container(
    node: Node<'_, '_>,
    footnote_links: &HashMap<usize, LinkRole>,
) -> bool {
    let name = node.tag_name().name().to_ascii_lowercase();
    if !matches!(name.as_str(), "div" | "section" | "ol" | "ul") {
        return false;
    }
    let semantic_name = [attribute_local(node, "class"), attribute_local(node, "id")]
        .into_iter()
        .flatten()
        .flat_map(|value| {
            value.split(|character: char| character.is_whitespace() || character == '-')
        })
        .any(|token| {
            matches!(
                token.to_ascii_lowercase().as_str(),
                "footnote" | "footnotes" | "endnote" | "endnotes"
            )
        });
    semantic_name
        && node
            .children()
            .filter(Node::is_element)
            .any(|child| note_entry_starts_at(child, footnote_links, false))
}

struct InlineCollector {
    fixed_nodes: Vec<roxmltree::NodeId>,
    page_positions: Vec<(String, u64)>,
    content: Vec<Inline>,
    preserve_whitespace: bool,
    last_was_space: bool,
}

impl InlineCollector {
    fn new(preserve_whitespace: bool) -> Self {
        Self {
            fixed_nodes: Vec::new(),
            page_positions: Vec::new(),
            content: Vec::new(),
            preserve_whitespace,
            last_was_space: true,
        }
    }

    fn push_text(&mut self, text: &str, style: TextStyle, link: Option<PublicationUrl>) {
        let normalized = if self.preserve_whitespace {
            text.to_owned()
        } else {
            let mut result = String::new();
            for character in text.chars() {
                if is_collapsible_html_whitespace(character) {
                    if !self.last_was_space {
                        result.push(' ');
                        self.last_was_space = true;
                    }
                } else {
                    result.push(character);
                    self.last_was_space = false;
                }
            }
            result
        };
        if normalized.is_empty() {
            return;
        }
        if let Some(Inline::Text(previous)) = self.content.last_mut()
            && previous.style == style
            && previous.link == link
        {
            previous.text.push_str(&normalized);
        } else {
            self.content.push(Inline::Text(TextRun {
                text: normalized,
                style,
                link,
            }));
        }
    }

    fn push_footnote_reference_marker(
        &mut self,
        marker: &str,
        style: TextStyle,
        link: Option<PublicationUrl>,
    ) {
        if !self.preserve_whitespace {
            if let Some(Inline::Text(previous)) = self.content.last_mut() {
                while previous
                    .text
                    .chars()
                    .next_back()
                    .is_some_and(|character| matches!(character, ' ' | '\u{00a0}'))
                {
                    previous.text.pop();
                }
                if previous.text.is_empty() {
                    self.content.pop();
                }
            }
            self.last_was_space = false;
        }
        self.push_text(marker, style, link);
    }

    fn push_break(&mut self) {
        self.content.push(Inline::Break);
        self.last_was_space = true;
    }

    fn push_block_break(&mut self) {
        if let Some(Inline::Text(run)) = self.content.last_mut() {
            while run.text.ends_with(' ') {
                run.text.pop();
            }
            if run.text.is_empty() {
                self.content.pop();
            }
        }
        if self.content.is_empty() || matches!(self.content.last(), Some(Inline::Break)) {
            return;
        }
        self.push_break();
    }

    fn push_math(&mut self, latex: &str, display: bool, size_scale: f32) {
        let latex = latex.trim().to_owned();
        if latex.is_empty() {
            return;
        }
        self.push_formula(rebook_publication::MathSource::from_latex(latex), display, size_scale);
    }

    fn push_formula(&mut self, source: rebook_publication::MathSource, display: bool, size_scale: f32) {
        self.content.push(Inline::Math(MathRun {
            original: None,
            source,
            display,
            size_scale,
        }));
        self.last_was_space = false;
    }

    fn push_image(&mut self, image: InlineImageRun) {
        self.content.push(Inline::Image(Box::new(image)));
        self.last_was_space = false;
    }

    fn finish(&mut self) {
        if let Some(Inline::Text(run)) = self.content.last_mut() {
            while run.text.ends_with(' ') {
                run.text.pop();
            }
        }
        self.content
            .retain(|inline| !matches!(inline, Inline::Text(run) if run.text.is_empty()));
    }
}

fn is_collapsible_html_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}' | '\u{000a}' | '\u{000c}' | '\u{000d}' | ' '
    )
}

fn is_authored_spacing_paragraph(node: Node<'_, '_>) -> bool {
    let mut has_spacing_marker = false;
    for descendant in node.descendants().skip(1) {
        if descendant.is_element() {
            let name = descendant.tag_name().name().to_ascii_lowercase();
            if matches!(name.as_str(), "img" | "image" | "svg" | "math") {
                return false;
            }
            if name == "br" {
                has_spacing_marker = true;
            }
            continue;
        }
        let Some(text) = descendant.text() else {
            continue;
        };
        for character in text.chars() {
            if !character.is_whitespace() {
                return false;
            }
            if matches!(character, '\u{00a0}' | '\u{3000}') {
                has_spacing_marker = true;
            }
        }
    }
    has_spacing_marker
}

#[derive(Clone, Copy)]
struct InlineParseContext<'a> {
    base: &'a PublicationUrl,
    styles: &'a StyleSheet,
    footnote_links: &'a HashMap<usize, LinkRole>,
    inline_images: bool,
    table_cell_images: bool,
    include_hidden: bool,
    skip_lists: bool,
    enable_math_delimiters: bool,
    inside_code: bool,
}

impl<'a> InlineParseContext<'a> {
    const fn new(
        base: &'a PublicationUrl,
        styles: &'a StyleSheet,
        footnote_links: &'a HashMap<usize, LinkRole>,
    ) -> Self {
        Self {
            base,
            styles,
            footnote_links,
            inline_images: false,
            table_cell_images: false,
            include_hidden: false,
            skip_lists: false,
            enable_math_delimiters: false,
            inside_code: false,
        }
    }

    const fn with_inline_images(mut self, enabled: bool) -> Self {
        self.inline_images = enabled;
        self
    }

    const fn with_hidden_content(mut self, enabled: bool) -> Self {
        self.include_hidden = enabled;
        self
    }

    const fn with_math_delimiters(mut self, enabled: bool) -> Self {
        self.enable_math_delimiters = enabled;
        self
    }

    const fn with_inside_code(mut self, enabled: bool) -> Self {
        self.inside_code = enabled;
        self
    }

    const fn without_nested_lists(mut self) -> Self {
        self.skip_lists = true;
        self
    }

    const fn with_table_cell_images(mut self) -> Self {
        // A cell has no separate block-image path. Retain even image-only and
        // publisher block images as inline boxes inside its existing grid slot.
        self.table_cell_images = true;
        self
    }
}

fn node_has_visible_text(node: Node<'_, '_>) -> bool {
    node.descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .any(|text| !text.trim().is_empty())
}

fn image_should_be_inline(node: Node<'_, '_>, context: &InlineParseContext<'_>) -> bool {
    context.table_cell_images
        || (context.inline_images && !context.styles.image_establishes_block_layout(node))
}

fn inline_image(
    node: Node<'_, '_>,
    inherited: TextStyle,
    context: &InlineParseContext<'_>,
) -> Option<InlineImageRun> {
    if !image_should_be_inline(node, context) || (!context.include_hidden && context.styles.visually_hidden(node)) {
        return None;
    }
    let src = image_sources::source(node)?;
    if src.is_empty() {
        return None;
    }
    Some(InlineImageRun {
        image: ImageBlock {
            decoration: None,
            ocr_text: None,
            formula_image: false,
            formula: None,
            href: context.styles.image_url(context.base, src)?,
            alt: attribute_local(node, "alt").unwrap_or_default().to_owned(),
            style: context.styles.image_style(node),
            source: None,
            text_layer: None,
        },
        size_scale: context
            .styles
            .inline_image_height_em(node)
            .map_or(inherited.size_scale, |height| height * inherited.size_scale),
        intrinsic_sizing: context.styles.inline_image_height_em(node).is_none(),
        vertical_align: context.styles.inline_image_alignment(node),
        presentation: attribute_local(node, "role")
            .is_some_and(|role| role.eq_ignore_ascii_case("presentation")),
    })
}

fn image_is_footnote_reference(
    image: Node<'_, '_>,
    footnote_links: &HashMap<usize, LinkRole>,
) -> bool {
    image.ancestors().skip(1).any(|ancestor| {
        ancestor.is_element()
            && ancestor.tag_name().name().eq_ignore_ascii_case("a")
            && footnote_links.get(&ancestor.range().start) == Some(&LinkRole::FootnoteReference)
    })
}

fn footnote_reference_image_marker(image: Node<'_, '_>) -> String {
    let accessible_text = [
        attribute_local(image, "alt"),
        attribute_local(image, "title"),
        attribute_local(image, "aria-label"),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|text| !text.is_empty());
    let note_text = attribute_local(image, "zy-footnote")
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or(accessible_text);

    if note_text.is_some_and(|text| text.contains("译者注")) {
        return "译".to_owned();
    }
    if let Some(marker) = accessible_text.and_then(normalize_footnote_marker) {
        return marker;
    }
    "注".to_owned()
}

fn collect_inline(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
) {
    collect_inline_with_block_boundaries(node, inherited, link, context, collector, false);
}

fn collect_table_cell_inline(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
) {
    collect_inline_with_block_boundaries(node, inherited, link, context, collector, true);
}

fn collect_inline_with_block_boundaries(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
    preserve_block_boundaries: bool,
) {
    for child in node.children() {
        collect_inline_node_with_block_boundaries(
            child,
            inherited,
            link,
            context,
            collector,
            preserve_block_boundaries,
        );
    }
}

fn collect_inline_node(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
) {
    collect_inline_node_with_block_boundaries(node, inherited, link, context, collector, false);
}

fn collect_inline_node_with_block_boundaries(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
    preserve_block_boundaries: bool,
) {
    if node.is_text() {
        let text = node.text().unwrap_or_default();
        if context.styles.capture_fixed && !text.trim().is_empty() {
            collector.fixed_nodes.push(node.id());
        }
        if context.enable_math_delimiters && !context.inside_code && !collector.preserve_whitespace {
            push_text_with_math_delimiters(text, inherited, link, collector);
        } else {
            collector.push_text(text, inherited, link.cloned());
        }
        return;
    }
    if !node.is_element() {
        return;
    }
    let name = node.tag_name().name().to_ascii_lowercase();
    if context.skip_lists && matches!(name.as_str(), "ul" | "ol" | "dl") {
        return;
    }
    if !context.include_hidden && context.styles.visually_hidden(node) {
        // Invisible inline text still owns its historical source offsets.
        // Mask those scalars instead of shifting later selections/annotations.
        let mut hidden = InlineCollector::new(collector.preserve_whitespace);
        hidden.last_was_space = collector.last_was_space;
        let mut hidden_context = *context;
        hidden_context.include_hidden = true;
        collect_inline_node_with_block_boundaries(node, inherited, link, &hidden_context,
            &mut hidden, preserve_block_boundaries);
        let count = hidden.content.iter().map(|inline| match inline {
            Inline::Text(r) => r.text.chars().count(),
            Inline::Ruby(r) => r.source_char_len(),
            Inline::Break => 1,
            _ => 0,
        }).sum::<usize>();
        collector.push_text(&"\u{2060}".repeat(count), inherited, link.cloned());
        collector.last_was_space = hidden.last_was_space;
        return;
    }
    if page_markers::is_marker(node) {
        let offset = collector.content.iter().map(|inline| match inline {
            Inline::Text(run) => run.text.chars().count() as u64,
            Inline::Ruby(run) => run.source_char_len() as u64,
            Inline::Break => 1, _ => 0,
        }).sum();
        collector.page_positions.push((page_markers::fragment(node), offset));
        let mut style = inherited;
        style.inline_role = InlineRole::PageMarker;
        let value: String = node.descendants().filter(Node::is_text).filter_map(|n| n.text()).collect();
        collector.push_text(&value, style, None);
        return;
    }
    if name == "ruby" {
        collect_ruby(node, inherited, link, context, collector);
        return;
    }
    if matches!(name.as_str(), "rt" | "rp" | "rtc") {
        return;
    }
    if name == "br" {
        collector.push_break();
        return;
    }
    if name == "img" || name == "image" {
        if inherited.link_role == LinkRole::FootnoteReference && link.is_some() {
            collector.push_footnote_reference_marker(
                &footnote_reference_image_marker(node),
                inherited,
                link.cloned(),
            );
        } else if let Some(image) = inline_image(node, inherited, context) {
            collector.push_image(image);
        } else if image_should_be_inline(node, context)
            && let Some(alt) = attribute_local(node, "alt")
            && !alt.is_empty()
        {
            collector.push_text(alt, inherited, link.cloned());
        }
        return;
    }
    if name == "math" {
        collector.push_formula(
            mathml::extract_mathml(node),
            mathml::is_display_mathml(node),
            inherited.size_scale,
        );
        return;
    }
    if name == "script" {
        if let Some(display) = math_tex_script_mode(node) {
            let latex = node
                .children()
                .filter(Node::is_text)
                .filter_map(|text| text.text())
                .collect::<String>();
            collector.push_math(&latex, display, inherited.size_scale);
        }
        return;
    }
    if name == "style" {
        return;
    }
    if preserve_block_boundaries && is_block_boundary(name.as_str())
        && !(page_markers::is_empty_wrapper(node) && !page_markers::has_spacing(context.styles, node))
    {
        collector.push_block_break();
    }

    let mut style = inherited;
    match name.as_str() {
        "strong" | "b" => {
            style.bold = true;
            style.bold_emphasis |= local_bold_span(node);
        }
        "em" => {
            style.italic = true;
            style.emphasis = true;
        }
        "i" => {
            style.italic = true;
            style.alternate_voice = true;
        }
        "cite" => {
            style.italic = true;
            style.citation = true;
        }
        "u" => style.underline = true,
        "s" | "del" | "strike" => style.strikethrough = true,
        "small" => {
            style.size_scale *= 0.85;
            style.inline_size_scale = Some(style.inline_size_scale.unwrap_or(1.0) * 0.85);
        }
        "big" => {
            style.size_scale *= 1.2;
            style.inline_size_scale = Some(style.inline_size_scale.unwrap_or(1.0) * 1.2);
        }
        "sup" => {
            style.baseline = TextBaseline::Superscript;
            style.size_scale *= 0.75;
        }
        "sub" => {
            style.baseline = TextBaseline::Subscript;
            style.size_scale *= 0.75;
        }
        _ => {}
    }
    if is_block_boundary(&name) {
        context
            .styles
            .apply_text_node(node, &mut style, inherited.size_scale);
        style.inline_size_scale = None;
    } else {
        context
            .styles
            .apply_inline_text_node(node, &mut style, inherited);
    }
    if collector.content.is_empty() && link.is_none() && !is_block_boundary(&name) && name != "a" {
        context.styles.mark_floating_initial(node, &mut style, inherited.size_scale);
    }
    if name == "span" {
        let classes = attribute_local(node, "class").unwrap_or_default();
        if classes
            .split_ascii_whitespace()
            .any(|class| matches!(class, "footnote" | "footnote1"))
        {
            style.inline_role = InlineRole::Footnote;
        }
        let is_math = classes
            .split_ascii_whitespace()
            .any(|class| matches!(class, "math" | "math-display"));
        if is_math {
            let display = classes
                .split_ascii_whitespace()
                .any(|class| class == "math-display");
            let latex = node
                .descendants()
                .filter(Node::is_text)
                .filter_map(|text| text.text())
                .collect::<String>();
            collector.push_math(&latex, display, style.size_scale);
            return;
        }
    }
    let child_context = if matches!(name.as_str(), "code" | "pre" | "kbd" | "samp" | "var") {
        context.with_inside_code(true)
    } else {
        *context
    };
    if name == "a" {
        let resolved = attribute_local(node, "href").and_then(|href| {
            PublicationUrl::website(href).or_else(|| context.base.resolve(href).ok())
        });
        style.link_role = context
            .footnote_links
            .get(&node.range().start)
            .copied()
            .unwrap_or_default();
        collect_inline_with_block_boundaries(
            node,
            style,
            resolved.as_ref().or(link),
            &child_context,
            collector,
            preserve_block_boundaries,
        );
    } else {
        collect_inline_with_block_boundaries(
            node,
            style,
            link,
            &child_context,
            collector,
            preserve_block_boundaries,
        );
    }
}

fn collect_ruby(
    node: Node<'_, '_>,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    context: &InlineParseContext<'_>,
    collector: &mut InlineCollector,
) {
    let mut style = inherited;
    context
        .styles
        .apply_inline_text_node(node, &mut style, inherited);
    let below = context
        .styles
        .cascaded_properties(node)
        .get("ruby-position")
        .is_some_and(|value| value.trim() == "under");
    let mut base = InlineCollector::new(collector.preserve_whitespace);
    base.last_was_space = collector.last_was_space;
    let mut explicit_bases = std::collections::VecDeque::new();
    let rtc = if node.children().any(|n| n.has_tag_name("rt")) {
        None
    } else {
        node.children()
            .find(|n| n.has_tag_name("rtc") && n.children().any(|c| c.has_tag_name("rt")))
    };
    for child in node.children().chain(
        rtc.into_iter()
            .flat_map(|n| n.children().filter(|c| c.has_tag_name("rt"))),
    ) {
        let name = if child.is_element() {
            child.tag_name().name()
        } else {
            ""
        };
        if name.eq_ignore_ascii_case("rp") || name.eq_ignore_ascii_case("rtc") {
            continue;
        }
        if name.eq_ignore_ascii_case("rb") {
            let mut explicit = InlineCollector::new(collector.preserve_whitespace);
            explicit.last_was_space = base.last_was_space;
            collect_inline_node(child, style, link, context, &mut explicit);
            base.last_was_space = explicit.last_was_space;
            explicit_bases.push_back(explicit.content);
            continue;
        }
        if !explicit_bases.is_empty()
            && child.is_text()
            && child.text().is_some_and(|s| s.trim().is_empty())
        {
            continue;
        }
        if name.eq_ignore_ascii_case("rt") {
            let mut annotation = InlineCollector::new(false);
            let mut annotation_style = style;
            annotation_style.size_scale *= 0.5;
            // Explicit rt styles are relative to the base, not the UA 50% default.
            context
                .styles
                .apply_text_node(child, &mut annotation_style, style.size_scale);
            collect_inline(child, annotation_style, None, context, &mut annotation);
            annotation.finish();
            let take_runs = |items: Vec<Inline>| {
                items
                    .into_iter()
                    .flat_map(|item| match item {
                        Inline::Text(run) => vec![run],
                        Inline::Ruby(run) => run.base,
                        _ => Vec::new(),
                    })
                    .collect::<Vec<_>>()
            };
            let base_runs = take_runs(
                explicit_bases
                    .pop_front()
                    .unwrap_or_else(|| std::mem::take(&mut base.content)),
            );
            let annotation_runs = take_runs(annotation.content);
            if !base_runs.is_empty() {
                collector
                    .content
                    .push(Inline::Ruby(Box::new(rebook_publication::RubyRun {
                        base: base_runs,
                        annotation: annotation_runs,
                        below,
                    })));
                collector.last_was_space = base.last_was_space;
            }
        } else {
            collect_inline_node(child, style, link, context, &mut base);
        }
    }
    for content in explicit_bases {
        base.content.extend(content);
    }
    // Unannotated trailing bases are ordinary text. No pronunciation is lost into prose.
    for item in base.content {
        match item {
            Inline::Text(run) => collector.push_text(&run.text, run.style, run.link),
            other => collector.content.push(other),
        }
    }
}

fn is_generic_block_container(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "center"
            | "div"
            | "figcaption"
            | "figure"
            | "footer"
            | "header"
            | "li"
            | "main"
            | "section"
    )
}

// An equation number is a media label, not prose evidence for quote inference.
// Explicit blockquotes still retain their authored semantics and media.
fn is_numbered_media_paragraph(node: Node<'_, '_>) -> bool {
    if !has_descendant_image(node) {
        return false;
    }
    let text = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|node| node.text())
        .collect::<String>();
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    let number = text
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| text.strip_prefix('（').and_then(|s| s.strip_suffix('）')));
    number.is_some_and(|number| {
        !number.is_empty()
            && number.len() <= 24
            && number
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | ' '))
    })
}

fn is_quote_text_candidate(node: Node<'_, '_>) -> bool {
    let has_text = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .any(|text| !text.trim().is_empty());
    if !node.is_element()
        || !is_block_boundary(node.tag_name().name().to_ascii_lowercase().as_str())
        || !has_text
    {
        return false;
    }
    !node.descendants().skip(1).any(|descendant| {
        descendant.is_element()
            && is_block_boundary(descendant.tag_name().name().to_ascii_lowercase().as_str())
    })
}

fn has_pullquote_semantics(node: Node<'_, '_>) -> bool {
    [attribute_local(node, "type"), attribute_local(node, "role")]
        .into_iter()
        .flatten()
        .flat_map(str::split_whitespace)
        .any(|kind| matches!(kind, "pullquote" | "doc-pullquote"))
}

fn effective_start_offset(style: BlockStyle) -> f32 {
    style
        .margin_start_fraction
        .mul_add(1_000.0, style.margin_start)
}

fn apply_default_blockquote_margin(style: &mut BlockStyle) {
    if effective_start_offset(style.clone()).abs() <= f32::EPSILON {
        style.margin_start = 24.0;
    }
}

fn quote_source_range(body: &[TextBlock], attribution: Option<&TextBlock>) -> Option<SourceRange> {
    let start = body.first()?.source.as_ref()?.start.clone();
    let end = attribution
        .and_then(|block| block.source.as_ref())
        .or_else(|| body.last()?.source.as_ref())?
        .end
        .clone();
    Some(SourceRange { start, end })
}

fn should_suppress_navigation(node: Node<'_, '_>, styles: &StyleSheet) -> bool {
    let navigation_type_is_metadata = attribute_local(node, "type").is_some_and(|types| {
        types.split_ascii_whitespace().any(|navigation_type| {
            matches!(
                navigation_type.to_ascii_lowercase().as_str(),
                "landmarks" | "page-list"
            )
        })
    });
    let role_is_metadata = attribute_local(node, "role").is_some_and(|roles| {
        roles.split_ascii_whitespace().any(|role| {
            matches!(
                role.to_ascii_lowercase().as_str(),
                "doc-landmarks" | "doc-pagelist"
            )
        })
    });
    let explicitly_hidden = node.attribute("hidden").is_some()
        || attribute_local(node, "aria-hidden")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let properties = styles.cascaded_properties(node);
    let hidden_by_css = properties
        .get("display")
        .is_some_and(|value| value == "none")
        || properties
            .get("visibility")
            .is_some_and(|value| matches!(value.as_str(), "hidden" | "collapse"));

    navigation_type_is_metadata || role_is_metadata || explicitly_hidden || hidden_by_css
}

fn is_structured_container(node: Node<'_, '_>) -> bool {
    node.is_element()
        && matches!(
            node.tag_name().name().to_ascii_lowercase().as_str(),
            "ul" | "ol" | "dl"
        )
}

fn has_named_ancestor(node: Node<'_, '_>, root: Node<'_, '_>, name: &str) -> bool {
    node.ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor != &root)
        .any(|ancestor| {
            ancestor.is_element() && ancestor.tag_name().name().eq_ignore_ascii_case(name)
        })
}

fn has_nested_structured_container_ancestor(node: Node<'_, '_>, root: Node<'_, '_>) -> bool {
    node.ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor != &root)
        .any(is_structured_container)
}

fn table_span(node: Node<'_, '_>, name: &str) -> u16 {
    attribute_local(node, name)
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(1)
        .clamp(1, 64)
}

fn has_descendant_image(node: Node<'_, '_>) -> bool {
    node.descendants().skip(1).any(|descendant| {
        descendant.is_element()
            && matches!(
                descendant.tag_name().name().to_ascii_lowercase().as_str(),
                "img" | "image"
            )
    })
}

fn has_explicit_paragraph_list_marker(node: Node<'_, '_>) -> bool {
    let marker = node.descendants().find(|descendant| {
        descendant.is_element()
            && descendant.tag_name().name().eq_ignore_ascii_case("span")
            && attribute_local(*descendant, "class").is_some_and(|classes| {
                classes
                    .split_ascii_whitespace()
                    .any(|class| class.eq_ignore_ascii_case("enumerator"))
            })
    });
    let Some(marker) = marker else {
        return false;
    };
    let marker = marker
        .descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .collect::<String>();
    is_semantic_bullet(marker.trim())
}

fn is_semantic_bullet(marker: &str) -> bool {
    matches!(marker, "•" | "◦" | "▪" | "‣" | "»")
}

fn is_semantic_bullet_char(marker: char) -> bool {
    matches!(marker, '•' | '◦' | '▪' | '‣' | '»')
}

fn strip_authored_list_marker(content: &mut Vec<Inline>) {
    let Some(marker_index) = content.iter().position(|inline| match inline {
        Inline::Text(run) => run
            .text
            .trim_start()
            .chars()
            .next()
            .is_some_and(is_semantic_bullet_char),
        Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => false,
    }) else {
        return;
    };
    let Inline::Text(run) = &mut content[marker_index] else {
        return;
    };
    let trimmed = run.text.trim_start();
    let marker_len = trimmed.chars().next().map_or(0, char::len_utf8);
    run.text = trimmed[marker_len..].trim_start().to_owned();
    if run.text.is_empty() {
        content.remove(marker_index);
    }
}

fn document_enables_math_delimiters(document: &Document<'_>) -> bool {
    document.descendants().any(|node| {
        if !node.is_element() {
            return false;
        }
        let name = node.tag_name().name();
        if name.eq_ignore_ascii_case("math") {
            return true;
        }
        if name.eq_ignore_ascii_case("script") {
            return attribute_local(node, "type").is_some_and(|t| {
                t.split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/x-mathjax-config"))
            });
        }
        false
    })
}

fn math_tex_script_mode(node: Node<'_, '_>) -> Option<bool> {
    if !node.is_element() || !node.tag_name().name().eq_ignore_ascii_case("script") {
        return None;
    }
    let ty = attribute_local(node, "type")?;
    let mut parts = ty.split(';');
    let mime = parts.next()?.trim();
    if !mime.eq_ignore_ascii_case("math/tex") {
        return None;
    }
    let display = parts.any(|param| {
        let mut kv = param.splitn(2, '=');
        let key = kv.next().map(str::trim).unwrap_or_default();
        let val = kv.next().map(str::trim).unwrap_or_default();
        key.eq_ignore_ascii_case("mode") && val.eq_ignore_ascii_case("display")
    });
    Some(display)
}

fn is_math_element(node: Node<'_, '_>) -> bool {
    if !node.is_element() {
        return false;
    }
    let name = node.tag_name().name();
    if name.eq_ignore_ascii_case("math") {
        return true;
    }
    if math_tex_script_mode(node).is_some() {
        return true;
    }
    name.eq_ignore_ascii_case("span")
        && attribute_local(node, "class").is_some_and(|classes| {
            classes
                .split_ascii_whitespace()
                .any(|class| matches!(class, "math" | "math-display"))
        })
}

fn is_display_math_element(node: Node<'_, '_>) -> bool {
    if !node.is_element() {
        return false;
    }
    let name = node.tag_name().name();
    if name.eq_ignore_ascii_case("math") {
        return mathml::is_display_mathml(node);
    }
    if let Some(display) = math_tex_script_mode(node) {
        return display;
    }
    name.eq_ignore_ascii_case("span")
        && attribute_local(node, "class").is_some_and(|classes| {
            classes
                .split_ascii_whitespace()
                .any(|class| class == "math-display")
        })
}

fn push_text_with_math_delimiters(
    text: &str,
    inherited: TextStyle,
    link: Option<&PublicationUrl>,
    collector: &mut InlineCollector,
) {
    let mut cursor = 0;
    let bytes = text.as_bytes();
    // Track closing delimiters already proven absent in the remainder of `text`
    // so repeated unclosed openers stay linear-time.
    let mut missing_paren = false;
    let mut missing_bracket = false;
    let mut missing_dollar = false;
    while cursor < bytes.len() {
        let Some((rel_start, open_len, close_delim, display)) =
            find_next_math_delimiter(&text[cursor..])
        else {
            collector.push_text(&text[cursor..], inherited, link.cloned());
            return;
        };
        let start = cursor + rel_start;
        let content_start = start + open_len;
        let already_missing = match close_delim {
            r"\)" => missing_paren,
            r"\]" => missing_bracket,
            "$$" => missing_dollar,
            _ => false,
        };
        if !already_missing {
            if let Some(rel_end) = find_unescaped_delimiter(&text[content_start..], close_delim) {
                let content = &text[content_start..content_start + rel_end];
                if !content.trim().is_empty() {
                    if start > cursor {
                        collector.push_text(&text[cursor..start], inherited, link.cloned());
                    }
                    collector.push_math(content, display, inherited.size_scale);
                    cursor = content_start + rel_end + close_delim.len();
                    continue;
                }
            } else {
                match close_delim {
                    r"\)" => missing_paren = true,
                    r"\]" => missing_bracket = true,
                    "$$" => missing_dollar = true,
                    _ => {}
                }
            }
        }
        // Unclosed or empty delimiter: emit up through the opening delimiter as plain text.
        collector.push_text(&text[cursor..content_start], inherited, link.cloned());
        cursor = content_start;
    }
}

fn find_next_math_delimiter(s: &str) -> Option<(usize, usize, &'static str, bool)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'(' => return Some((i, 2, r"\)", false)),
                b'[' => return Some((i, 2, r"\]", true)),
                b'\\' | b'$' => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
        } else if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            return Some((i, 2, "$$", true));
        }
        i += 1;
    }
    None
}

fn find_unescaped_delimiter(s: &str, close: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(pos) = s[offset..].find(close) {
        let abs = offset + pos;
        let backslashes = s[..abs].bytes().rev().take_while(|&b| b == b'\\').count();
        if backslashes % 2 == 0 {
            return Some(abs);
        }
        offset = abs + 1;
    }
    None
}

fn contains_display_math(node: Node<'_, '_>) -> bool {
    node.descendants()
        .skip(1)
        .any(is_display_math_element)
}

fn has_only_math_content(node: Node<'_, '_>) -> bool {
    fn visit(parent: Node<'_, '_>, seen_math: &mut bool) -> bool {
        for child in parent.children() {
            if child.is_text() {
                if child.text().is_some_and(|t| !t.trim().is_empty()) {
                    return false;
                }
            } else if child.is_element() {
                if is_math_element(child) {
                    *seen_math = true;
                    continue;
                }
                let name = child.tag_name().name();
                if name.eq_ignore_ascii_case("span")
                    || name.eq_ignore_ascii_case("em")
                    || name.eq_ignore_ascii_case("i")
                    || name.eq_ignore_ascii_case("b")
                    || name.eq_ignore_ascii_case("strong")
                {
                    if !visit(child, seen_math) {
                        return false;
                    }
                } else {
                    return false;
                }
            }
        }
        true
    }
    let mut seen_math = false;
    visit(node, &mut seen_math) && seen_math
}

// A complete paragraph wrapper may be the publisher's default typeface.
// Nested/local emphasis remains independent even when the whole paragraph is bold.
fn local_bold_span(node: Node<'_, '_>) -> bool {
    if is_block_boundary(node.tag_name().name()) { return false; }
    let Some(block) = node.ancestors().skip(1).find(|n| n.is_element() && is_block_boundary(n.tag_name().name())) else { return true; };
    let count = |n: Node<'_, '_>| n.descendants().filter(Node::is_text)
        .filter_map(|n| n.text()).flat_map(str::chars).filter(|c| !c.is_whitespace()).count();
    let nested = node.ancestors().skip(1).take_while(|n| *n != block)
        .any(|n| n.is_element() && matches!(n.tag_name().name(), "b" | "strong"));
    nested || count(node) < count(block)
}

fn is_block_boundary(name: &str) -> bool {
    is_generic_block_container(name)
        || matches!(
            name,
            "blockquote"
                | "html"
                | "body"
                | "dd"
                | "dl"
                | "dt"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "hr"
                | "img"
                | "image"
                | "nav"
                | "ol"
                | "p"
                | "pre"
                | "table"
                | "ul"
        )
}

#[derive(Clone, Copy)]
struct QuoteLayoutMetrics {
    start: f32,
    end: f32,
    before: f32,
    after: f32,
}

impl QuoteLayoutMetrics {
    fn has_symmetric_inset(self) -> bool {
        const MIN_HORIZONTAL_INSET: f32 = 4.0;
        let symmetry_tolerance = 4.0_f32.max(self.start.max(self.end) * 0.25);
        self.start >= MIN_HORIZONTAL_INSET
            && self.end >= MIN_HORIZONTAL_INSET
            && (self.start - self.end).abs() <= symmetry_tolerance
    }

    fn compatible_with(self, other: Self) -> bool {
        let horizontal_tolerance =
            4.0_f32.max(self.start.max(self.end).max(other.start).max(other.end) * 0.25);
        (self.start - other.start).abs() <= horizontal_tolerance
            && (self.end - other.end).abs() <= horizontal_tolerance
    }

    fn has_vertical_boundary(self) -> bool {
        const MIN_VERTICAL_SPACING: f32 = 0.5;
        self.before > MIN_VERTICAL_SPACING || self.after > MIN_VERTICAL_SPACING
    }
}

#[derive(Default)]
struct StyleSheet {
    capture_fixed: bool,
    document: Option<PublicationUrl>,
    embedded: Option<EmbeddedResolver>,
    ignore_body_margins: bool,
    rules: Vec<StyleRule>,
    first_letter_rules: Vec<StyleRule>,
    first_letter_index: RuleIndex,
    marker_rules: Vec<(Selector, Option<rebook_publication::ListMarkerFormat>)>,
    rule_index: RuleIndex,
    // A sheet belongs to one parsed document. Never retain node IDs across
    // section parses, where roxmltree starts numbering nodes again.
    cascaded_cache: RefCell<NodeStyleCache>,
    box_cache: RefCell<
        HashMap<roxmltree::NodeId, Option<std::sync::Arc<rebook_publication::AuthoredBox>>>,
    >,
    visibility_cache: RefCell<HashMap<roxmltree::NodeId, bool>>,
    next_order: usize,
    root_font_size: Option<f32>,
    font_faces: font_faces::FontFaces,
    font_cache: RefCell<font_faces::FontStateCache>,
    has_font_families: bool,
}

struct StyleRule {
    selector: Selector,
    specificity: u16,
    order: usize,
    declarations: Vec<(String, String)>,
    important_declarations: Vec<(String, String)>,
}

struct SimpleSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl StyleSheet {
    fn image_url(&self, base: &PublicationUrl, src: &str) -> Option<PublicationUrl> {
        if src
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
        {
            return (self.embedded.as_ref()?)(src);
        }
        base.resolve(src).ok().map(|x| x.resource_url())
    }

    fn list_marker_format(&self, list: Node<'_, '_>) -> Option<rebook_publication::ListMarkerFormat> {
        let properties = self.cascaded_properties(list);
        let authored = properties.get("list-style-type").map(String::as_str)
            .or_else(|| attribute_local(list, "type"));
        match authored {
            Some("lower-alpha" | "lower-latin" | "a") => Some(rebook_publication::ListMarkerFormat::LowerAlpha),
            Some("upper-alpha" | "upper-latin" | "A") => Some(rebook_publication::ListMarkerFormat::UpperAlpha),
            _ => self.marker_rules.iter().rev().find(|(selector,_)| selector.matches(list)).and_then(|(_, format)| *format),
        }
    }

    fn visually_hidden(&self, node: Node<'_, '_>) -> bool {
        if let Some(hidden) = self.visibility_cache.borrow().get(&node.id()) { return *hidden }
        let hidden = node.attribute("hidden").is_some()
            || self.cascaded_properties(node).get("display")
                .is_some_and(|display| display.trim().eq_ignore_ascii_case("none"))
            || self.cascaded_properties(node).get("opacity").is_some_and(|value|
                value.trim().trim_end_matches('%').parse::<f32>()
                    .is_ok_and(|opacity| opacity.is_finite() && opacity <= 0.0))
            || offscreen::hidden(&self.cascaded_properties(node))
            || node.ancestors().skip(1).find(Node::is_element).is_some_and(|parent| self.visually_hidden(parent));
        self.visibility_cache.borrow_mut().insert(node.id(), hidden);
        hidden
    }
    #[cfg(test)]
    fn from_document(
        document: &Document<'_>,
        base: &PublicationUrl,
        load_stylesheet: &mut impl FnMut(&PublicationUrl) -> Option<String>,
    ) -> Self {
        Self::from_document_with_fonts(document, base, load_stylesheet, &mut |_| None)
    }

    fn from_document_with_fonts(
        document: &Document<'_>,
        base: &PublicationUrl,
        load_stylesheet: &mut impl FnMut(&PublicationUrl) -> Option<String>,
        font_metadata: &mut impl FnMut(&PublicationUrl) -> Option<FontTraits>,
    ) -> Self {
        let mut sheet = Self {
            document: Some(base.clone()),
            ..Self::default()
        };
        let mut css_budget = css_imports::Budget::default();
        for node in document.descendants().filter(Node::is_element) {
            match node.tag_name().name().to_ascii_lowercase().as_str() {
                "style" => {
                    let css = node
                        .descendants()
                        .filter(Node::is_text)
                        .filter_map(|text| text.text())
                        .collect::<String>();
                    css_imports::add(&mut sheet, &css, base, load_stylesheet, &mut css_budget, 0);
                }
                "link"
                    if attribute_local(node, "rel").is_some_and(|rel| {
                        rel.split_ascii_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("stylesheet"))
                    }) =>
                {
                    let Some(href) = attribute_local(node, "href") else {
                        continue;
                    };
                    let Ok(href) = base.resolve(href).map(|url| url.resource_url()) else {
                        continue;
                    };
                    if let Some(css) = css_budget.load(&href, load_stylesheet) {
                        css_imports::add(&mut sheet, &css, &href, load_stylesheet, &mut css_budget, 0);
                    }
                }
                _ => {}
            }
        }
        sheet.has_font_families |= document.descendants().filter(Node::is_element)
            .any(|n| attribute_local(n, "style").is_some_and(|s| {
                let (normal, important) = split_declarations(s);
                normal.iter().chain(&important).any(|(name,_)| name == "font-family" || name == "font")
            }));
        if !sheet.font_faces.is_empty() {
            let used = document.descendants().filter(Node::is_element).filter_map(|n|
                sheet.cascaded_properties(n).get("font-family").and_then(|v| font_faces::primary_family(v)))
                .collect::<HashSet<_>>();
            sheet.font_faces.prepare(&used, font_metadata);
        }
        // The root's own rem units refer to the initial font size, not itself.
        sheet.root_font_size = sheet
            .cascaded_properties(document.root_element())
            .get("font-size")
            .and_then(|value| FontSize::parse(value))
            .and_then(|size| size.resolve(1.0, 1.0));
        sheet
    }

    #[cfg(test)]
    fn add_css(&mut self, css: &str) {
        self.add_css_with_base(css, &PublicationUrl::parse("stylesheet.css").unwrap());
    }

    fn add_css_with_base(&mut self, css: &str, base: &PublicationUrl) {
        self.cascaded_cache.get_mut().clear();
        self.visibility_cache.get_mut().clear();
        self.font_cache.get_mut().clear();
        let css = strip_css_comments(css);
        let mut cursor = 0;
        while let Some(relative_open) = css[cursor..].find('{') {
            let open = cursor + relative_open;
            let Some(close) = matching_brace(&css, open) else {
                break;
            };
            let prelude = css[cursor..open].trim();
            if prelude.eq_ignore_ascii_case("@font-face") {
                self.font_faces.add(&css[open + 1..close], base);
            } else if !prelude.starts_with('@') {
                let (mut declarations, mut important_declarations) =
                    split_declarations(&css[open + 1..close]);
                for entries in [&mut declarations, &mut important_declarations] {
                    if entries
                        .iter()
                        .any(|(name, _)| matches!(name.as_str(), "background" | "background-image"))
                    {
                        entries.push(("background-image-base".into(), base.to_string()));
                    }
                }
                self.has_font_families |= declarations.iter().chain(&important_declarations)
                    .any(|(name,_)| name == "font-family" || name == "font");
                for raw_selector in prelude.split(',') {
                    if let Some(raw) = raw_selector.trim().strip_suffix("::first-letter")
                        .or_else(|| raw_selector.trim().strip_suffix(":first-letter"))
                    {
                        if let Some(selector) = Selector::parse(raw) {
                            self.first_letter_index.insert(self.first_letter_rules.len(), &selector);
                            self.first_letter_rules.push(StyleRule {
                                specificity: selector.specificity(), selector, order: self.next_order,
                                declarations: declarations.clone(),
                                important_declarations: important_declarations.clone(),
                            });
                        }
                        continue;
                    }
                    // Generated list counters are read separately: pseudo-element
                    // styles must never leak onto an ordinary text run.
                    if let Some(parent) = raw_selector.trim().strip_suffix("::before")
                        .and_then(|s| s.trim_end().strip_suffix("li"))
                        .map(|s| s.trim_end().trim_end_matches('>').trim_end())
                        .and_then(Selector::parse)
                    {
                        let format = declarations.iter().chain(&important_declarations)
                            .find(|(name, _)| name == "content")
                            .and_then(|(_, value)| if value.contains("lower-alpha") { Some(rebook_publication::ListMarkerFormat::LowerAlpha) } else if value.contains("upper-alpha") { Some(rebook_publication::ListMarkerFormat::UpperAlpha) } else { None });
                        self.marker_rules.push((parent, format));
                    }
                    let Some(selector) = Selector::parse(raw_selector) else {
                        continue;
                    };
                    self.rule_index.insert(self.rules.len(), &selector);
                    self.rules.push(StyleRule {
                        specificity: selector.specificity(),
                        selector,
                        order: self.next_order,
                        declarations: declarations.clone(),
                        important_declarations: important_declarations.clone(),
                    });
                }
                self.next_order = self.next_order.saturating_add(1);
            }
            cursor = close.saturating_add(1);
        }
    }

    fn block_style(&self, node: Node<'_, '_>, mut style: BlockStyle) -> BlockStyle {
        let mut ancestors = node
            .ancestors()
            .filter(Node::is_element)
            .collect::<Vec<_>>();
        ancestors.reverse();
        for ancestor in ancestors {
            let inherited_only = ancestor != node;
            let properties = self.cascaded_properties(ancestor);
            if let Some(direction) = attribute_local(ancestor, "dir").and_then(parse_text_direction)
            {
                style.direction = direction;
            }
            apply_block_properties(&mut style, &properties, inherited_only);
            if let Some(mut visual) = self.visual_box(ancestor, &properties) {
                if let Some(parent) = style.decoration.take() {
                    let inner = std::sync::Arc::make_mut(&mut visual);
                    if matches!(node.tag_name().name(), "td" | "th") {
                        inner.collapse |= parent.collapse;
                        if inner.fill.is_none() {
                            inner.fill = parent.fill;
                        }
                        if inner.borders.is_none() && parent.collapse {
                            inner.borders = parent.borders;
                        }
                    } else {
                        inner.parent = Some(parent);
                    }
                }
                style.decoration = Some(visual);
            }
            if !inherited_only {
                style.clear_floats = clear_float_value(&properties, || self.is_rtl(ancestor));
            }
            if let Some(alignment) =
                attribute_local(ancestor, "align").and_then(parse_text_alignment)
            {
                style.align = alignment;
                style.authored_alignment = Some(alignment);
                style.logical_alignment = false;
            }
        }
        style
    }

    fn table_cell_alignment(&self, cell: Node<'_, '_>) -> Option<TextAlignment> {
        self.table_scoped_text_alignment(cell).or_else(|| {
            cell.descendants()
                .skip(1)
                .filter(|node| {
                    node.is_element()
                        && is_block_boundary(node.tag_name().name().to_ascii_lowercase().as_str())
                })
                .find_map(|node| self.declared_text_alignment(node))
        })
    }

    fn table_scoped_text_alignment(&self, cell: Node<'_, '_>) -> Option<TextAlignment> {
        let mut ancestors = Vec::new();
        for ancestor in cell.ancestors().filter(Node::is_element) {
            let tag = ancestor.tag_name().name().to_ascii_lowercase();
            ancestors.push(ancestor);
            if tag == "table" {
                break;
            }
        }
        ancestors.reverse();
        ancestors.into_iter().fold(None, |alignment, ancestor| {
            if let Some(declared) = self.declared_text_alignment(ancestor) {
                Some(declared)
            } else if self
                .cascaded_properties(ancestor)
                .get("text-align")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("inherit"))
            {
                self.inherited_text_alignment(ancestor)
            } else {
                alignment
            }
        })
    }

    fn inherited_text_alignment(&self, node: Node<'_, '_>) -> Option<TextAlignment> {
        let mut ancestors = node
            .ancestors()
            .filter(Node::is_element)
            .collect::<Vec<_>>();
        ancestors.reverse();
        ancestors.into_iter().fold(None, |alignment, ancestor| {
            self.declared_text_alignment(ancestor).or(alignment)
        })
    }

    fn declared_text_alignment(&self, node: Node<'_, '_>) -> Option<TextAlignment> {
        self.cascaded_properties(node)
            .get("text-align")
            .and_then(|value| parse_text_alignment(value))
            .or_else(|| attribute_local(node, "align").and_then(parse_text_alignment))
    }

    fn sole_content_block_alignment(&self, node: Node<'_, '_>) -> Option<TextAlignment> {
        let mut container = node;
        loop {
            let mut sole_element = None;
            for child in container.children() {
                if child.is_text() && child.text().is_some_and(|text| !text.trim().is_empty()) {
                    return None;
                }
                if child.is_element() && sole_element.replace(child).is_some() {
                    return None;
                }
            }
            let child = sole_element?;
            let properties = self.cascaded_properties(child);
            let establishes_block_box = properties.get("display").is_some_and(|display| {
                matches!(
                    display.split_ascii_whitespace().next(),
                    Some("block" | "inline-block" | "flow-root" | "list-item" | "table-cell")
                )
            });
            if establishes_block_box {
                return self.inherited_text_alignment(child);
            }
            container = child;
        }
    }

    fn has_visual_boundary(&self, node: Node<'_, '_>) -> bool {
        let properties = self.cascaded_properties(node);
        let visible_paint = |value: &str| {
            let value = value.trim();
            !value.is_empty()
                && !matches!(
                    value,
                    "none" | "transparent" | "inherit" | "initial" | "unset"
                )
                && value != "0"
        };
        [
            "background",
            "background-color",
            "border",
            "border-left",
            "border-right",
        ]
        .into_iter()
        .any(|name| {
            properties
                .get(name)
                .is_some_and(|value| visible_paint(value))
        }) || [
            "padding-left",
            "padding-right",
            "padding-top",
            "padding-bottom",
            "padding-inline-start",
            "padding-inline-end",
        ]
        .into_iter()
        .any(|name| {
            properties
                .get(name)
                .and_then(|value| css_length(value))
                .is_some_and(|value| value > 0.0)
        })
    }

    fn quote_layout_metrics(&self, node: Node<'_, '_>) -> QuoteLayoutMetrics {
        const REFERENCE_WIDTH: f32 = 1_000.0;

        let properties = self.cascaded_properties(node);
        let horizontal = |logical: &str, physical: &str| {
            properties
                .get(logical)
                .or_else(|| properties.get(physical))
                .and_then(|value| css_horizontal_length(value))
                .map(|(pixels, fraction)| fraction.mul_add(REFERENCE_WIDTH, pixels))
                .unwrap_or(0.0)
        };
        let vertical = |logical: &str, physical: &str| {
            properties
                .get(logical)
                .or_else(|| properties.get(physical))
                .and_then(|value| css_length(value))
                .filter(|value| value.is_finite())
                .unwrap_or(0.0)
        };

        let start = horizontal("margin-inline-start", "margin-left")
            + horizontal("padding-inline-start", "padding-left");
        let end = horizontal("margin-inline-end", "margin-right")
            + horizontal("padding-inline-end", "padding-right");
        let before = vertical("margin-block-start", "margin-top")
            + vertical("padding-block-start", "padding-top");
        let after = vertical("margin-block-end", "margin-bottom")
            + vertical("padding-block-end", "padding-bottom");

        QuoteLayoutMetrics {
            start,
            end,
            before,
            after,
        }
    }

    fn grouped_quote_body_layout(&self, node: Node<'_, '_>) -> Option<QuoteLayoutMetrics> {
        let layout = self.quote_layout_metrics(node);
        layout.has_symmetric_inset().then_some(layout)
    }

    fn has_sibling_quote_attribution_role(
        &self,
        node: Node<'_, '_>,
        body_layout: QuoteLayoutMetrics,
        body_text_style: TextStyle,
        body_has_vertical_boundary: bool,
    ) -> bool {
        let attribution_layout = self.quote_layout_metrics(node);
        let attribution_text_style =
            self.text_style_for_block(node, TextBlockKind::QuoteAttribution);
        let has_role = attribution_text_style.size_scale + 0.05 < body_text_style.size_scale
            || attribution_text_style.italic != body_text_style.italic
            || attribution_layout.start + 4.0 < body_layout.start
            || attribution_layout.end + 4.0 < body_layout.end
            || starts_with_attribution_marker(node)
            || first_visible_text_has_attribution_markup(node);
        let has_related_inset = attribution_layout.compatible_with(body_layout)
            || attribution_layout.start + 4.0 < body_layout.start
            || attribution_layout.end + 4.0 < body_layout.end;
        has_role
            && has_related_inset
            && (body_has_vertical_boundary || attribution_layout.has_vertical_boundary())
    }

    fn has_distinct_quote_typography(&self, node: Node<'_, '_>) -> bool {
        let properties = self.cascaded_properties(node);
        let parent_properties = node
            .parent()
            .filter(Node::is_element)
            .map(|parent| self.cascaded_properties(parent));
        let differs_from_parent = |name: &str| {
            properties.get(name).is_some_and(|value| {
                let value = value.trim();
                !value.is_empty()
                    && !matches!(value, "inherit" | "initial" | "unset" | "normal")
                    && parent_properties
                        .as_ref()
                        .and_then(|parent| parent.get(name))
                        .is_none_or(|parent| parent.trim() != value)
            })
        };
        differs_from_parent("font-family")
            || differs_from_parent("font-style")
            || differs_from_parent("font-weight")
            || self.declared_text_alignment(node) == Some(TextAlignment::Center)
    }

    fn has_standalone_quote_layout(&self, node: Node<'_, '_>) -> bool {
        const MIN_VERTICAL_SPACING: f32 = 0.5;
        let layout = self.quote_layout_metrics(node);
        layout.has_symmetric_inset()
            && layout.before > MIN_VERTICAL_SPACING
            && layout.after > MIN_VERTICAL_SPACING
    }

    fn text_style_for_block(&self, node: Node<'_, '_>, kind: TextBlockKind) -> TextStyle {
        let mut ancestors = node
            .ancestors()
            .filter(Node::is_element)
            .collect::<Vec<_>>();
        ancestors.reverse();
        let mut style = TextStyle::default();
        for ancestor in ancestors {
            let inherited_size = style.size_scale;
            if ancestor == node {
                apply_semantic_block_style(kind, &mut style, inherited_size);
                if kind.is_heading() || kind == TextBlockKind::Preformatted {
                    // Semantic block defaults establish their own size. A body
                    // keyword must not flatten every heading; explicit CSS on
                    // the heading can still override or inherit the body size.
                    let inherits_size = self
                        .cascaded_properties(ancestor)
                        .get("font-size")
                        .is_some_and(|value| {
                            matches!(
                                value.trim().to_ascii_lowercase().as_str(),
                                "inherit" | "unset"
                            )
                        });
                    if !inherits_size {
                        style.keyword_size_scale = None;
                    }
                }
            }
            self.apply_text_node(ancestor, &mut style, inherited_size);
        }
        style
    }

    fn inline_image_height_em(&self, node: Node<'_, '_>) -> Option<f32> {
        let properties = self.cascaded_properties(node);
        properties
            .get("height")
            .map(String::as_str)
            .or_else(|| attribute_local(node, "height"))
            .and_then(inline_em_length)
    }

    fn image_establishes_block_layout(&self, node: Node<'_, '_>) -> bool {
        let properties = self.cascaded_properties(node);
        // Floating blockifies even an explicitly inline replaced element.
        if self.float_container(node).is_some() {
            return true;
        }
        let display = properties
            .get("display")
            .and_then(|value| value.split_ascii_whitespace().next());
        if matches!(display, Some("inline" | "inline-block")) {
            return false;
        }
        if matches!(
            display,
            Some(
                "block"
                    | "flow-root"
                    | "flex"
                    | "grid"
                    | "list-item"
                    | "table"
                    | "table-row"
                    | "table-cell"
            )
        ) {
            return true;
        }
        if properties
            .get("float")
            .is_some_and(|value| !matches!(value.trim(), "none" | "initial" | "unset"))
            || properties
                .get("position")
                .is_some_and(|value| matches!(value.trim(), "absolute" | "fixed"))
        {
            return true;
        }

        // Size is deliberately only a fallback. A near-column-width authored
        // image without an explicit display value is almost certainly a figure,
        // while small and tall formula rasters remain governed by text context.
        properties
            .get("width")
            .and_then(|value| image_length(value))
            .is_some_and(|width| matches!(width, ImageLength::Fraction(value) if value >= 0.8))
    }

    fn inline_image_alignment(&self, node: Node<'_, '_>) -> InlineImageAlignment {
        let properties = self.cascaded_properties(node);
        match properties
            .get("vertical-align")
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("middle") => InlineImageAlignment::Middle,
            Some("text-top") => InlineImageAlignment::TextTop,
            Some("text-bottom") => InlineImageAlignment::TextBottom,
            Some("top") => InlineImageAlignment::Top,
            Some("bottom") => InlineImageAlignment::Bottom,
            Some("super") => InlineImageAlignment::Super,
            Some("sub") => InlineImageAlignment::Sub,
            _ => InlineImageAlignment::Baseline,
        }
    }

    fn is_rtl(&self, node: Node<'_, '_>) -> bool {
        node.ancestors()
            .filter(Node::is_element)
            .find_map(|element| {
                let props = self.cascaded_properties(element);
                match props
                    .get("direction")
                    .map(String::as_str)
                    .or_else(|| attribute_local(element, "dir"))
                {
                    Some("rtl") => Some(true),
                    Some("ltr") => Some(false),
                    _ => None,
                }
            })
            .unwrap_or(false)
    }

    fn float_container<'a, 'input>(
        &self,
        node: Node<'a, 'input>,
    ) -> Option<(Node<'a, 'input>, bool)> {
        for element in node.ancestors().filter(Node::is_element).take(5) {
            if element != node
                && !matches!(
                    element.tag_name().name(),
                    "figure" | "span" | "a" | "div" | "p"
                )
            {
                break;
            }
            let props = self.cascaded_properties(element);
            let right = match props.get("float").map(String::as_str) {
                Some("left") => false,
                Some("right") => true,
                Some("inline-start") => self.is_rtl(element),
                Some("inline-end") => !self.is_rtl(element),
                _ => continue,
            };
            if element != node
                && element.tag_name().name() != "figure"
                && (node_has_visible_text(element)
                    || element
                        .descendants()
                        .filter(|n| {
                            n.is_element() && matches!(n.tag_name().name(), "img" | "image")
                        })
                        .take(2)
                        .count()
                        != 1)
            {
                return None;
            }
            return Some((element, right));
        }
        None
    }

    fn image_style(&self, node: Node<'_, '_>) -> ImageStyle {
        let properties = self.cascaded_properties(node);
        let mut style = ImageStyle {
            width: image_context::dimension(self, node, &properties, "width"),
            height: image_context::dimension(self, node, &properties, "height"),
            ..ImageStyle::default()
        };
        if let Some((element, right)) = self.float_container(node) {
            let props = self.cascaded_properties(element);
            style.float_right = Some(right);
            let adjacent = if right { "left" } else { "right" };
            let outside = if right { "right" } else { "left" };
            let length = |name: &str| {
                props
                    .get(name)
                    .and_then(|v| css_length(v))
                    .unwrap_or(0.0)
                    .max(0.0)
            };
            style.float_gap =
                length(&format!("margin-{adjacent}")) + length(&format!("padding-{adjacent}"));
            style.float_outer =
                length(&format!("margin-{outside}")) + length(&format!("padding-{outside}"));
            style.margin_before = length("margin-top");
            style.margin_after = length("margin-bottom");
        }
        style.min_width = properties.get("min-width").and_then(|v| image_length(v));
        style.min_height = properties.get("min-height").and_then(|v| image_length(v));
        if let Some(value) = properties
            .get("max-width")
            .and_then(|value| image_length(value))
        {
            style.max_width = Some(value);
        }
        if let Some(value) = properties
            .get("max-height")
            .and_then(|value| image_length(value))
        {
            style.max_height = Some(value);
        }
        if let Some(value) = properties
            .get("margin-top")
            .and_then(|value| css_length(value))
        {
            style.margin_before = value;
        }
        if let Some(value) = properties
            .get("margin-bottom")
            .and_then(|value| css_length(value))
        {
            style.margin_after = value;
        }
        style
    }

    fn apply_text_node(&self, node: Node<'_, '_>, style: &mut TextStyle, inherited_size: f32) {
        let was_bold = style.bold;
        let properties = self.cascaded_properties(node);
        let root_size = if node.parent().is_some_and(|parent| parent.is_root()) {
            1.0
        } else {
            self.root_font_size.unwrap_or(1.0)
        };
        apply_text_properties(style, &properties, inherited_size, root_size);
        decoration::text(
            style,
            &properties,
            root_size,
            matches!(
                node.tag_name().name(),
                "span"
                    | "a"
                    | "em"
                    | "strong"
                    | "mark"
                    | "b"
                    | "i"
                    | "code"
                    | "small"
                    | "rt"
                    | "ruby"
                    | "u"
            ),
        );

        if let Some(traits) = self.font_traits(node) {
            style.bold = traits.bold;
            style.italic = traits.italic;
        }
        if style.bold && !was_bold && properties.get("font-weight").is_some_and(|v| v == "bold" || v == "bolder" || v.parse::<u16>().is_ok_and(|w| w >= 600)) {
            style.bold_emphasis |= local_bold_span(node);
        }
        if !style.bold { style.bold_emphasis = false; }
        if let Some(language) = attribute_local(node, "lang") {
            style.language = TextLanguage::from_bcp47(language);
        }
    }

    fn apply_inline_text_node(
        &self,
        node: Node<'_, '_>,
        style: &mut TextStyle,
        inherited: TextStyle,
    ) {
        self.apply_text_node(node, style, inherited.size_scale);
        let properties = self.cascaded_properties(node);
        if inherited.size_scale > 0.0
            && let Some(size) = properties
                .get("font-size")
                .and_then(|value| FontSize::parse(value))
                .and_then(|size| {
                    size.resolve(inherited.size_scale, self.root_font_size.unwrap_or(1.0))
                })
        {
            let relative = inherited.inline_size_scale.unwrap_or(1.0) * size / inherited.size_scale;
            if relative.is_finite() {
                // An explicit declaration replaces small/big's default on this
                // element, while nested declarations retain their local ratio.
                style.inline_size_scale = (relative != 1.0 && !font_size_covers_block(node))
                    .then_some(relative);
            }
        }
    }

    fn cascaded_properties(&self, node: Node<'_, '_>) -> Rc<HashMap<String, String>> {
        if let Some(properties) = self.cascaded_cache.borrow().get(node.id()) {
            return properties;
        }
        let matching = self.rule_index.matching(node, &self.rules);

        let mut properties = HashMap::new();
        for rule in &matching {
            insert_declarations(&mut properties, rule.declarations.iter().cloned());
        }
        let (inline, inline_important) = attribute_local(node, "style")
            .map(split_declarations)
            .unwrap_or_default();
        if inline
            .iter()
            .any(|(name, _)| matches!(name.as_str(), "background" | "background-image"))
        {
            properties.remove("background-image-base");
        }
        insert_declarations(&mut properties, inline);
        // Importance precedes specificity and inline author styles. Retain the
        // indexed cascade's sorted order within each priority layer.
        for rule in &matching {
            insert_declarations(&mut properties, rule.important_declarations.iter().cloned());
        }
        if inline_important
            .iter()
            .any(|(name, _)| matches!(name.as_str(), "background" | "background-image"))
        {
            properties.remove("background-image-base");
        }
        insert_declarations(&mut properties, inline_important);
        if self.ignore_body_margins && node.tag_name().name().eq_ignore_ascii_case("body") {
            properties.retain(|name, _| name != "margin" && !name.starts_with("margin-"));
        }
        let properties = Rc::new(properties);
        self.cascaded_cache
            .borrow_mut()
            .insert(node.id(), Rc::clone(&properties));
        properties
    }
}

/// An inline wrapper around all content establishes the block's authored base
/// size, rather than a local size contrast within that block.
fn font_size_covers_block(mut node: Node<'_, '_>) -> bool {
    while let Some(parent) = node.parent().filter(Node::is_element) {
        if parent.children().any(|sibling| sibling != node
            && (node_has_visible_text(sibling)
                || sibling.is_element() && matches!(sibling.tag_name().name(), "img" | "image" | "ruby")))
        {
            return false;
        }
        if is_block_boundary(&parent.tag_name().name().to_ascii_lowercase()) {
            return true;
        }
        node = parent;
    }
    false
}

impl SimpleSelector {
    fn parse(raw: &str) -> Option<Self> {
        let mut rest = raw.trim();
        if rest.is_empty()
            || rest
                .chars()
                .any(|character| character.is_whitespace() || ">+~[:*".contains(character))
        {
            return None;
        }

        let mut selector = Self {
            tag: None,
            id: None,
            classes: Vec::new(),
        };
        if !rest.starts_with('.') && !rest.starts_with('#') {
            let (tag, tail) = take_css_identifier(rest)?;
            selector.tag = Some(tag.to_ascii_lowercase());
            rest = tail;
        }
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix('.') {
                let (value, next) = take_css_identifier(tail)?;
                selector.classes.push(value.to_owned());
                rest = next;
            } else {
                let (value, next) = take_css_identifier(rest.strip_prefix('#')?)?;
                selector.id = Some(value.to_owned());
                rest = next;
            }
        }
        Some(selector)
    }

    fn specificity(&self) -> u16 {
        u16::from(self.id.is_some()) * 100
            + u16::try_from(self.classes.len()).unwrap_or(u16::MAX) * 10
            + u16::from(self.tag.is_some())
    }

    fn matches(&self, node: Node<'_, '_>) -> bool {
        if self
            .tag
            .as_deref()
            .is_some_and(|tag| !node.tag_name().name().eq_ignore_ascii_case(tag))
        {
            return false;
        }
        if self
            .id
            .as_deref()
            .is_some_and(|id| attribute_local(node, "id").is_none_or(|candidate| candidate != id))
        {
            return false;
        }
        let classes = attribute_local(node, "class").unwrap_or_default();
        self.classes.iter().all(|class| {
            classes
                .split_ascii_whitespace()
                .any(|candidate| candidate == class)
        })
    }
}

fn apply_semantic_block_style(kind: TextBlockKind, style: &mut TextStyle, inherited_size: f32) {
    match kind {
        TextBlockKind::Heading(level) | TextBlockKind::HeadingOrdinal(level) => {
            style.bold = true;
            style.size_scale = inherited_size
                * match level {
                    1 => 1.5,
                    2 => 1.3,
                    3 => 1.15,
                    _ => 1.05,
                };
        }
        TextBlockKind::Preformatted => style.size_scale = inherited_size * 0.9,
        _ => {}
    }
}

fn apply_block_properties(
    style: &mut BlockStyle,
    properties: &HashMap<String, String>,
    inherited_only: bool,
) {
    if let Some(direction) = properties
        .get("direction")
        .and_then(|value| parse_text_direction(value))
    {
        style.direction = direction;
    }
    // Reading IR flattens nested HTML boxes into blocks. Preserve the start-side
    // offset contributed by every containing box so authored lists keep their
    // visual hierarchy after flattening.
    for property in [
        properties
            .get("margin-inline-start")
            .or_else(|| properties.get("margin-left")),
        properties
            .get("padding-inline-start")
            .or_else(|| properties.get("padding-left")),
    ]
    .into_iter()
    .flatten()
    {
        if let Some((pixels, fraction)) = css_horizontal_length(property) {
            style.margin_start += pixels;
            style.margin_start_fraction += fraction;
        }
    }
    if let Some(alignment) = properties
        .get("text-align")
        .and_then(|value| parse_text_alignment(value))
    {
        style.align = alignment;
        style.authored_alignment = Some(alignment);
        style.logical_alignment = properties.get("text-align").is_some_and(|value| {
            matches!(value.trim().to_ascii_lowercase().as_str(), "start" | "end")
        });
    }
    if let Some(value) = properties
        .get("text-indent")
        .and_then(|value| css_length(value))
    {
        style.indent = value;
    }
    if let Some(value) = properties
        .get("line-height")
        .and_then(|value| css_line_height(value))
    {
        style.line_height = value;
    }
    if inherited_only {
        return;
    }
    if let Some(value) = properties
        .get("margin-top")
        .and_then(|value| css_length(value))
    {
        style.margin_before = value;
    }
    if let Some(value) = properties
        .get("margin-bottom")
        .and_then(|value| css_length(value))
    {
        style.margin_after = value;
    }
}

fn parse_text_alignment(value: &str) -> Option<TextAlignment> {
    match value.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => Some(TextAlignment::Start),
        "center" => Some(TextAlignment::Center),
        "right" | "end" => Some(TextAlignment::End),
        "justify" => Some(TextAlignment::Justify),
        _ => None,
    }
}

fn parse_text_direction(value: &str) -> Option<rebook_publication::TextDirection> {
    use rebook_publication::TextDirection;
    match value.trim().to_ascii_lowercase().as_str() {
        "rtl" => Some(TextDirection::Rtl),
        "ltr" | "initial" => Some(TextDirection::Ltr),
        "auto" => Some(TextDirection::Auto),
        _ => None,
    }
}

fn apply_text_properties(
    style: &mut TextStyle,
    properties: &HashMap<String, String>,
    inherited_size: f32,
    root_size: f32,
) {
    if let Some(declaration) = properties.get("font-size")
        && let Some(value) =
            FontSize::parse(declaration).and_then(|size| size.resolve(inherited_size, root_size))
    {
        style.size_scale = value;
        match declaration.trim().to_ascii_lowercase().as_str() {
            "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large"
            | "xxx-large" | "smaller" | "larger" => {
                style.keyword_size_scale = Some(value);
            }
            "inherit" | "unset" => {}
            // Explicit lengths/reset override an inherited keyword, but are not
            // themselves opted into unified typesetting.
            _ => style.keyword_size_scale = None,
        }
    }
    if let Some(value) = properties.get("font-weight") {
        style.bold = value == "bold"
            || value == "bolder"
            || value.parse::<u16>().is_ok_and(|weight| weight >= 600);
    }
    if let Some(value) = properties.get("font-style") {
        style.italic = matches!(value.as_str(), "italic" | "oblique");
    }
    if let Some(value) = properties
        .get("text-decoration-line")
        .or_else(|| properties.get("text-decoration"))
    {
        style.underline = value.contains("underline");
        style.strikethrough = value.contains("line-through");
    }
    if let Some(color) = properties.get("color").and_then(|value| css_color(value)) {
        style.color = color;
    }
    if let Some(value) = properties.get("vertical-align") {
        style.baseline = match value.trim().to_ascii_lowercase().as_str() {
            "super" => TextBaseline::Superscript,
            "sub" => TextBaseline::Subscript,
            "baseline" => TextBaseline::Normal,
            _ => style.baseline,
        };
    }
    if let Some(value) = properties.get("hyphens") {
        style.hyphenation = match value.trim().to_ascii_lowercase().as_str() {
            "none" => HyphenationMode::None,
            "manual" => HyphenationMode::Manual,
            "auto" => HyphenationMode::Auto,
            _ => style.hyphenation,
        };
    }
}

fn insert_declarations(
    properties: &mut HashMap<String, String>,
    declarations: impl IntoIterator<Item = (String, String)>,
) {
    for (name, value) in declarations {
        if decoration::insert(properties, &name, &value) {
            continue;
        }
        if name == "font" {
            if let Some(expanded) = font_faces::expand_shorthand(&value) {
                insert_declarations(properties, expanded);
            }
            continue;
        }
        // Invalid declarations must not erase an earlier usable font size.
        if name == "font-size" && FontSize::parse(&value).is_none() {
            continue;
        }
        if name == "inset" {
            if let Some((top, right, bottom, left)) = box_sides(&value) {
                properties.insert("top".into(), top.to_owned());
                properties.insert("right".into(), right.to_owned());
                properties.insert("bottom".into(), bottom.to_owned());
                properties.insert("left".into(), left.to_owned());
            }
        } else if name == "margin" {
            if let Some((top, right, bottom, left)) = box_sides(&value) {
                properties.insert("margin-top".into(), top.to_owned());
                properties.insert("margin-right".into(), right.to_owned());
                properties.insert("margin-bottom".into(), bottom.to_owned());
                properties.insert("margin-left".into(), left.to_owned());
            }
        } else if name == "padding" {
            if let Some((top, right, bottom, left)) = box_sides(&value) {
                properties.insert("padding-top".into(), top.to_owned());
                properties.insert("padding-right".into(), right.to_owned());
                properties.insert("padding-bottom".into(), bottom.to_owned());
                properties.insert("padding-left".into(), left.to_owned());
            }
        } else if matches!(
            name.as_str(),
            "margin-inline" | "padding-inline" | "margin-block" | "padding-block"
        ) {
            if let Some((start, end)) = axis_sides(&value) {
                let axis = name
                    .strip_prefix("margin-")
                    .or_else(|| name.strip_prefix("padding-"))
                    .expect("matched box-axis property");
                let prefix = if name.starts_with("margin-") {
                    "margin"
                } else {
                    "padding"
                };
                properties.insert(format!("{prefix}-{axis}-start"), start.to_owned());
                properties.insert(format!("{prefix}-{axis}-end"), end.to_owned());
            }
        } else {
            properties.insert(name, value);
        }
    }
}

fn take_css_identifier(input: &str) -> Option<(&str, &str)> {
    let end = input
        .char_indices()
        .find_map(|(index, character)| {
            (character.is_ascii() && !character.is_ascii_alphanumeric() && !matches!(character, '-' | '_')).then_some(index)
        })
        .unwrap_or(input.len());
    (end > 0).then(|| input.split_at(end))
}

fn strip_css_comments(css: &str) -> String {
    let mut output = String::with_capacity(css.len());
    let mut remaining = css;
    while let Some(start) = remaining.find("/*") {
        output.push_str(&remaining[..start]);
        let Some(end) = remaining[start + 2..].find("*/") else {
            return output;
        };
        remaining = &remaining[start + end + 4..];
    }
    output.push_str(remaining);
    output
}

fn matching_brace(css: &str, open: usize) -> Option<usize> {
    let mut depth = 0_u32;
    for (relative, character) in css[open..].char_indices() {
        match character {
            '{' => depth = depth.saturating_add(1),
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(open + relative);
                }
            }
            _ => {}
        }
    }
    None
}

fn box_sides(value: &str) -> Option<(&str, &str, &str, &str)> {
    let values = value.split_ascii_whitespace().collect::<Vec<_>>();
    match values.as_slice() {
        [all] => Some((all, all, all, all)),
        [vertical, horizontal] => Some((vertical, horizontal, vertical, horizontal)),
        [top, horizontal, bottom] => Some((top, horizontal, bottom, horizontal)),
        [top, right, bottom, left] => Some((top, right, bottom, left)),
        _ => None,
    }
}

fn axis_sides(value: &str) -> Option<(&str, &str)> {
    let values = value.split_ascii_whitespace().collect::<Vec<_>>();
    match values.as_slice() {
        [both] => Some((both, both)),
        [start, end] => Some((start, end)),
        _ => None,
    }
}

fn declarations_with_priority(style: &str) -> impl Iterator<Item = (String, String, bool)> + '_ {
    decoration::split(style, ';')
        .into_iter()
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            let (value, important) = value
                .rsplit_once('!')
                .filter(|(_, suffix)| suffix.trim().eq_ignore_ascii_case("important"))
                .map_or((value, false), |(value, _)| (value, true));
            let name = name.trim().to_ascii_lowercase();
            let name = match name.as_str() {
                "-webkit-transform" => "transform".to_owned(),
                "-webkit-transform-origin" => "transform-origin".to_owned(),
                _ => name,
            };
            let value = if matches!(name.as_str(), "background-image" | "background")
                && value.contains('(')
            {
                value.trim().to_owned()
            } else {
                value.trim().to_ascii_lowercase()
            };
            if matches!(
                name.as_str(),
                "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height"
            ) && image_length(&value).is_none()
                && !matches!(
                    value.as_str(),
                    "auto"
                        | "none"
                        | "inherit"
                        | "initial"
                        | "unset"
                        | "revert"
                        | "revert-layer"
                        | "min-content"
                        | "max-content"
                        | "fit-content"
                        | "stretch"
                )
                && !["calc(", "var(", "min(", "max(", "clamp(", "fit-content("]
                    .iter()
                    .any(|prefix| value.starts_with(prefix))
            {
                return None;
            }
            Some((name, value, important))
        })
}

type CssDeclarations = Vec<(String, String)>;

fn split_declarations(style: &str) -> (CssDeclarations, CssDeclarations) {
    let mut normal = Vec::new();
    let mut important = Vec::new();
    for (name, value, priority) in declarations_with_priority(style) {
        if priority { important.push((name, value)); } else { normal.push((name, value)); }
    }
    (normal, important)
}

fn clear_float_value(properties: &HashMap<String, String>, rtl: impl FnOnce() -> bool) -> u8 {
    match properties.get("clear").map(String::as_str) {
        Some("left") => 1,
        Some("right") => 2,
        Some("both") => 3,
        Some("inline-start") => {
            if rtl() {
                2
            } else {
                1
            }
        }
        Some("inline-end") => {
            if rtl() {
                1
            } else {
                2
            }
        }
        _ => 0,
    }
}

fn text_block_text_for_label(text: &TextBlock) -> String {
    text.content.iter().flat_map(Inline::text_runs).map(|run| run.text.as_str()).collect()
}

fn is_equation_label(text: &str) -> bool {
    let text = text.trim();
    ((text.starts_with('(') && text.ends_with(')')) || (text.starts_with('（') && text.ends_with('）')))
        && text.chars().count() <= 24 && text.chars().any(|c| c.is_ascii_digit())
}

fn floating_label(container: Node<'_, '_>, styles: &StyleSheet) -> Option<String> {
    let mut children = container.children().filter(|n| n.is_element() || n.is_text() && !n.text().unwrap_or_default().trim().is_empty());
    let first = children.next()?;
    let body = children.next()?;
    if !first.is_element() || !body.is_element()
        || !matches!(first.tag_name().name(), "span" | "a")
        || !matches!(body.tag_name().name(), "div" | "p")
        || styles.cascaded_properties(first).get("float").map(String::as_str) != Some("left")
        || !node_has_visible_text(body)
    { return None; }
    let value = first.descendants().filter_map(|n| n.is_text().then(|| n.text()).flatten()).collect::<String>();
    let value = value.trim();
    let number = value.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '.' | ':' | '（' | '）'));
    (!number.is_empty() && number.len() <= 6 && number.chars().all(|c| c.is_ascii_digit()))
        .then(|| value.to_owned())
}

fn css_length(value: &str) -> Option<f32> {
    const BASE_FONT_SIZE: f32 = 16.0;
    let value = value.trim();
    let (number, scale) = if let Some(number) = value.strip_suffix("px") {
        (number, 1.0)
    } else if let Some(number) = value.strip_suffix("rem") {
        (number, BASE_FONT_SIZE)
    } else if let Some(number) = value.strip_suffix("em") {
        (number, BASE_FONT_SIZE)
    } else if let Some(number) = value.strip_suffix("pt") {
        (number, 96.0 / 72.0)
    } else {
        (value, 1.0)
    };
    number.trim().parse::<f32>().ok().map(|v| v * scale)
}

fn css_horizontal_length(value: &str) -> Option<(f32, f32)> {
    if let Some(percent) = value.trim().strip_suffix('%') {
        return percent
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
            .map(|value| (0.0, value / 100.0));
    }
    css_length(value)
        .filter(|value| value.is_finite())
        .map(|value| (value, 0.0))
}

fn css_line_height(value: &str) -> Option<f32> {
    let value = value.trim();
    let parsed = if let Some(em) = value.strip_suffix("em") {
        em.parse::<f32>().ok()
    } else if let Some(percent) = value.strip_suffix('%') {
        percent.parse::<f32>().ok().map(|number| number / 100.0)
    } else if let Some(px) = value.strip_suffix("px") {
        px.parse::<f32>().ok().map(|number| number / 16.0)
    } else {
        value.parse::<f32>().ok()
    }?;
    (0.8..=4.0).contains(&parsed).then_some(parsed)
}

fn css_color(value: &str) -> Option<Rgba> {
    let c = color::parse_color(value.trim())
        .ok()?
        .to_alpha_color::<color::Srgb>()
        .to_rgba8();
    Some(Rgba {
        red: c.r,
        green: c.g,
        blue: c.b,
        alpha: c.a,
    })
}

fn image_length(value: &str) -> Option<ImageLength> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") || value.eq_ignore_ascii_case("none") {
        return None;
    }
    // Nonzero unitless dimensions are HTML hints, not valid CSS lengths.
    if value.parse::<f32>().is_ok_and(|n| n != 0.0) { return None; }
    if let Some(percent) = value.strip_suffix('%') {
        let fraction = percent.trim().parse::<f32>().ok()? / 100.0;
        return (fraction.is_finite() && fraction >= 0.0).then_some(ImageLength::Fraction(fraction));
    }
    let pixels = css_length(value)?;
    (pixels.is_finite() && pixels >= 0.0).then_some(ImageLength::Pixels(pixels))
}

fn inline_em_length(value: &str) -> Option<f32> {
    let value = value.trim();
    if value.ends_with("rem") {
        return None;
    }
    let em = value.strip_suffix("em")?.trim().parse::<f32>().ok()?;
    em.is_finite().then_some(em.max(0.0))
}

fn attribute_local<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name().eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_body_margin_filter_keeps_padding_child_spacing_and_source_anchors() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        for (body_margin, start, fraction) in [
            ("margin:2em !important", 47.0, 0.0),
            ("margin:2em; margin-inline-start:10% !important", 15.0, 0.1),
        ] {
            let xml = format!(r#"<html><head/><body style="{body_margin};padding-left:3px">
                <h2 id="title" style="margin-left:9px;margin-top:13px">Title</h2>
                <div style="margin-left:7px"><p id="text" style="margin-left:5px;margin-top:11px;text-indent:9px">Body text</p></div>
                <ul style="margin-left:11px"><li style="margin-left:13px">List item</li></ul>
                </body></html>"#);
            let parse = |ignore_body_margins| parse_section_with_hints_and_image_classifier(
                &xml, &descriptor, |_| None, |_| false,
                SectionParseHints { ignore_body_margins, ..Default::default() },
            ).unwrap();
            let original = parse(false);
            let filtered = parse(true);
            let text = |section: &Section| section.blocks.iter().flat_map(Block::text_blocks).cloned().collect::<Vec<_>>();
            let before = text(&original);
            let after = text(&filtered);
            assert_eq!(before.len(), after.len());
            assert_eq!(original.anchors, filtered.anchors);
            for (before, after) in before.iter().zip(&after) {
                assert_eq!(before.source, after.source);
                assert_eq!(before.content, after.content);
                assert_eq!(before.kind, after.kind);
            }
            assert_close(before[1].style.margin_start, start);
            assert_close(before[1].style.margin_start_fraction, fraction);
            assert_close(after[0].style.margin_start, 12.0);
            assert_close(after[0].style.margin_before, 13.0);
            assert_close(after[1].style.margin_start, 15.0);
            assert_close(after[1].style.margin_start_fraction, 0.0);
            assert_close(after[1].style.margin_before, 11.0);
            assert_close(after[1].style.indent, 9.0);
            assert_close(after[2].style.margin_start, 27.0);
            assert_eq!(parse(false), original, "filtering one parse cannot alter the default desktop parse");
        }
    }

    #[test]
    fn failed_quote_scan_does_not_skip_a_valid_suffix_with_a_different_inset() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        // 24px is compatible with 20px, and 29px with 24px, but not 20px.
        // The failed 20px scan must not suppress the valid 24px quotation.
        let xml = "<html><body><p style='margin-left:20px'>Prose A</p><p style='margin-left:20px'>Prose B</p><p style='margin-left:24px'>Quote A</p><p style='margin-left:29px'>Quote B</p><p style='text-align:right'>Author</p></body></html>";
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        assert_eq!(section.blocks.len(), 3);
        assert!(matches!(&section.blocks[0], Block::Text(_)));
        assert!(matches!(&section.blocks[1], Block::Text(_)));
        let Block::Quote(quote) = &section.blocks[2] else {
            panic!("valid suffix must remain a quote")
        };
        assert_eq!(quote.body.len(), 2);
        assert!(quote.attribution.is_some());
    }

    #[test]
    fn repeated_asymmetric_inset_prose_reuses_failed_quote_scans() {
        let xml = format!(
            "<html><body>{}</body></html>",
            (0..825)
                .map(|index| format!("<p style='margin-left:20px'>Reference {index}</p>\n"))
                .collect::<String>()
        );
        let document = Document::parse(&xml).unwrap();
        let href = PublicationUrl::parse("chapter.xhtml").unwrap();
        let styles = StyleSheet::from_document(&document, &href, &mut |_| None);
        let mut classify_image = |_: &PublicationUrl| false;
        let mut parser = ReadingIrParser::new(
            SpineItemId::new("chapter").unwrap(),
            href,
            styles,
            HashMap::new(),
            &mut classify_image,
        );
        parser
            .parse_children(
                document
                    .descendants()
                    .find(|node| node.has_tag_name("body"))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(parser.blocks.len(), 825);
        assert!(
            parser
                .blocks
                .iter()
                .all(|block| matches!(block, Block::Text(_)))
        );
        assert_eq!(parser.failed_indented_quotes.len(), 825);
        assert_eq!(parser.indented_quote_candidates.len(), 825);
        #[cfg(debug_assertions)]
        assert!(
            parser.indented_quote_nodes <= 1650,
            "must not rescan every remaining suffix"
        );
    }

    #[test]
    fn direction_and_logical_alignment_inherit_and_allow_local_overrides() {
        use rebook_publication::TextDirection;
        let descriptor = SpineItem {
            id: SpineItemId::new("rtl").unwrap(),
            href: PublicationUrl::parse("Text/rtl.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = parse_section(r#"<html><head><style>.override {direction:ltr;text-align:left}.logical {text-align:end}</style></head><body><div dir="rtl"><p><a href="http://www.heliconbooks.com">http://www.heliconbooks.com</a></p><p class="override" dir="rtl">English</p><p class="logical">עברית</p><p dir="auto">auto</p></div></body></html>"#, &descriptor, |_| None).unwrap();
        let blocks: Vec<_> = section
            .blocks
            .iter()
            .filter_map(|block| {
                if let Block::Text(text) = block {
                    Some(text)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(blocks[0].style.direction, TextDirection::Rtl);
        assert_eq!(blocks[0].style.align, TextAlignment::Start);
        assert!(blocks[0].style.logical_alignment);
        assert_eq!(blocks[1].style.direction, TextDirection::Ltr);
        assert!(!blocks[1].style.logical_alignment);
        assert_eq!(blocks[2].style.direction, TextDirection::Rtl);
        assert_eq!(blocks[2].style.align, TextAlignment::End);
        assert!(blocks[2].style.logical_alignment);
        assert_eq!(blocks[3].style.direction, TextDirection::Auto);
    }

    #[test]
    fn ruby_pairs_keep_annotations_out_of_prose_and_source_offsets() {
        let descriptor = SpineItem {
            id: SpineItemId::new("ruby").unwrap(),
            href: PublicationUrl::parse("Text/ruby.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html><head><style>rt {font-size:50%}</style></head><body><p>前<ruby>山路<rp>（</rp><rt>やまみち</rt><rp>）</rp>智<rt>ち</rt></ruby>後</p></body></html>"#;
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let Block::Text(block) = &section.blocks[0] else {
            panic!()
        };
        let prose: String = block
            .content
            .iter()
            .flat_map(Inline::text_runs)
            .map(|r| r.text.as_str())
            .collect();
        assert_eq!(prose, "前山路智後");
        assert_eq!(block.source.as_ref().unwrap().end.text_offset, 5);
        let ruby: Vec<_> = block
            .content
            .iter()
            .filter_map(|i| match i {
                Inline::Ruby(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(ruby.len(), 2);
        assert_eq!(ruby[0].base_text(), "山路");
        assert_eq!(ruby[0].annotation[0].text, "やまみち");
        assert!((ruby[0].annotation[0].style.size_scale - 0.5).abs() < 0.01);
        assert_eq!(ruby[1].base_text(), "智");
        let xml = r#"<html><body><p><ruby style="ruby-position:under"><rb>山</rb><rb>路</rb><rt>やま</rt><rt>みち</rt></ruby></p></body></html>"#;
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let Block::Text(block) = &section.blocks[0] else {
            panic!()
        };
        let ruby: Vec<_> = block
            .content
            .iter()
            .filter_map(|i| match i {
                Inline::Ruby(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(ruby.len(), 2);
        assert_eq!(ruby[0].base_text(), "山");
        assert_eq!(ruby[1].base_text(), "路");
        assert_eq!(ruby[1].annotation[0].text, "みち");
        assert!(ruby.iter().all(|r| r.below));
    }

    fn collect_text_blocks<'a>(blocks: &'a [Block], output: &mut Vec<&'a TextBlock>) {
        for block in blocks {
            match block {
                Block::Text(block) => output.push(block),
                Block::Note(note) => collect_text_blocks(&note.blocks, output),
                _ => {}
            }
        }
    }

    fn all_text_blocks(section: &Section) -> Vec<&TextBlock> {
        let mut blocks = Vec::new();
        collect_text_blocks(&section.blocks, &mut blocks);
        blocks
    }

    fn text_block_text(block: &TextBlock) -> String {
        block
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Math(run) => Some(run.source.copy_text()),
                Inline::Ruby(_) | Inline::Image(_) => None,
                Inline::Break => Some("\n"),
            })
            .collect()
    }

    fn note_text(note: &NoteBlock) -> String {
        note.blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(text_block_text(block)),
                Block::Note(note) => Some(note_text(note)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn captures_mathml_in_table_cells_and_keeps_tex_sources() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html><body><table><tr><th><math display="block" alttext="one half">
            <mfrac><mn>1</mn><mn>2</mn></mfrac>
            </math></th><td><script type="math/tex">E=mc^2</script></td></tr></table></body></html>"#;
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let formulas: Vec<_> = section.blocks.iter().flat_map(Block::text_blocks)
            .flat_map(|text| text.content.iter()).filter_map(|inline| match inline {
                Inline::Math(run) => Some(run),
                _ => None,
            }).collect();
        assert_eq!(formulas.len(), 2);
        assert!(formulas[0].display);
        assert!(matches!(formulas[0].source, rebook_publication::MathSource::PresentationMathMl { .. }));
        assert_eq!(formulas[0].source.readable_text(), "one half");
        assert_eq!(formulas[1].source.as_latex(), Some("E=mc^2"));
    }

    #[test]
    fn centered_padded_image_paragraph_is_not_a_quote() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = parse_section(
            r#"<html><head><style>.fig {margin-top:2em;margin-bottom:0.5em;padding-left:5px;padding-right:5px;padding-top:5px;text-align:center}</style></head><body>
            <p>Before the illustration.</p>
            <div class="pageavoid" id="f1"><p class="fig"><img src="typewriter.jpg" alt="image"/></p>
            <p class="figleg"><span>FIGURE 1.1</span> Typewriter.</p></div>
            <p>After the illustration.</p></body></html>"#,
            &descriptor,
            |_| None,
        ).unwrap();
        assert!(
            matches!(&section.blocks[1], Block::Figure(figure)
                if figure.images.len()==1 && figure.images[0].href.path()=="OPS/typewriter.jpg"
                && figure.captions.len()==1 && figure.captions[0].kind==TextBlockKind::Caption)
        );
        assert!(
            !section
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Quote(_)))
        );
    }

    #[test]
    fn numbered_formula_images_are_not_inferred_as_quotes() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = parse_section(
            r#"<html><head><style>.fig {margin-top:2em;margin-bottom:0.5em;padding-left:5px;padding-right:5px;padding-top:5px;text-align:center}.icon1 {vertical-align:middle}.eqnum {float:right}</style></head><body>
            <p class="fig"><a id="formula7"/><img class="icon1" src="si8.gif"/> <span class="eqnum">(2.7)</span></p>
            <p class="fig"><a id="formula8"/><img class="icon1" src="si9.gif"/> <span class="eqnum">(2.8)</span></p>
            <p class="fig"><img class="icon1" src="si10.gif"/> <span class="eqnum">（A.9）</span></p>
            </body></html>"#,
            &descriptor, |_| None,
        ).unwrap();
        assert_eq!(section.blocks.len(), 3);
        for block in &section.blocks {
            let Block::Text(text) = block else {
                panic!("expected formula paragraph: {block:?}")
            };
            assert_eq!(text.kind, TextBlockKind::Paragraph);
            assert!(
                text.content
                    .iter()
                    .any(|inline| matches!(inline, Inline::Image(_)))
            );
            assert!(text_block_text(text).contains('.'));
        }
    }

    #[test]
    fn mixed_image_paragraphs_still_support_quote_inference() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        for image_style in ["", "display:block"] {
            let xml = format!(
                r#"<html><body><p style="margin:2em 5px;text-align:center">Quoted words <img src="illustration.jpg" style="{image_style}"/> continue here.</p></body></html>"#
            );
            let section = parse_section(&xml, &descriptor, |_| None).unwrap();
            let quote = section
                .blocks
                .iter()
                .find_map(|block| {
                    if let Block::Quote(quote) = block {
                        Some(quote)
                    } else {
                        None
                    }
                })
                .expect("mixed prose must remain eligible for quote inference");
            assert_eq!(quote.body.len(), 1);
            assert!(text_block_text(&quote.body[0]).contains("Quoted words"));
            let inline_count = quote.body[0]
                .content
                .iter()
                .filter(|inline| matches!(inline, Inline::Image(_)))
                .count();
            let block_count = section
                .blocks
                .iter()
                .filter(|block| matches!(block, Block::Image(_)))
                .count();
            assert_eq!(
                inline_count + block_count,
                1,
                "retain the image exactly once"
            );
            assert_eq!(inline_count, usize::from(image_style.is_empty()));
        }
        let explicit = parse_section(
            r#"<html><body><blockquote><p>Explicit quotation <img src="illustration.jpg"/></p></blockquote></body></html>"#,
            &descriptor, |_| None,
        ).unwrap();
        assert!(
            matches!(&explicit.blocks[0], Block::Quote(quote) if quote.body[0].content.iter().any(|inline| matches!(inline, Inline::Image(_))))
        );
    }

    #[test]
    fn preserves_authored_indent_except_for_normalized_list_items() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .indented { text-indent: 2em; }
            .bullet { margin-left: 2em; text-indent: -1em; }
        </style></head><body>
            <h2 class="indented">Heading</h2>
            <div class="indented">Container prose</div>
            <p class="indented">Paragraph prose</p>
            <p class="bullet"><span class="enumerator">•</span> List item</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let text_blocks = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(text_blocks.len(), 4);
        assert!(matches!(text_blocks[0].kind, TextBlockKind::Heading(2)));
        assert!(text_blocks[0].style.indent > 0.0);
        assert_eq!(text_blocks[1].kind, TextBlockKind::Paragraph);
        assert!(text_blocks[1].style.indent > 0.0);
        assert_eq!(text_blocks[2].kind, TextBlockKind::Paragraph);
        assert!(text_blocks[2].style.indent > 0.0);
        assert!(matches!(
            text_blocks[3].kind,
            TextBlockKind::ListItem { .. }
        ));
        assert!(text_blocks[3].style.indent.abs() < f32::EPSILON);
    }

    #[test]
    fn applies_external_class_styles_and_inline_cascade() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><link rel="stylesheet" href="styles/book.css"/></head>
            <body><div class="centered"><p class="body" style="text-align:right">
                Hello <span class="emphasis">world</span>
            </p></div><img class="figure" src="images/chart.png" width="640"/></body>
        </html>"#;
        let css = r"
            .centered { text-align: center; }
            p.body {
                font-size: 1.25em;
                line-height: 1.8em;
                margin: 2em 0 1em;
                text-indent: 2em;
            }
            .emphasis { font-weight: bold; color: #123456; }
            img.figure { width: 80%; max-width: 420px; max-height: 60%; }
        ";
        let mut loaded = false;

        let section = parse_section(xml, &descriptor, |href| {
            loaded = true;
            assert_eq!(href.path(), "OPS/styles/book.css");
            Some(css.into())
        })
        .unwrap();

        assert!(loaded);
        let Some(Block::Text(block)) = section.blocks.first() else {
            panic!("expected a text block");
        };
        assert_eq!(block.style.align, TextAlignment::End);
        assert_eq!(block.style.authored_alignment, Some(TextAlignment::End));
        assert_close(block.style.line_height, 1.8);
        assert_close(block.style.margin_before, 32.0);
        assert_close(block.style.margin_after, 16.0);
        assert_close(block.style.indent, 32.0);
        let Inline::Text(regular) = &block.content[0] else {
            panic!("expected regular text");
        };
        assert_close(regular.style.size_scale, 1.25);
        let Inline::Text(emphasis) = &block.content[1] else {
            panic!("expected emphasized text");
        };
        assert!(emphasis.style.bold);
        assert_eq!(emphasis.style.color.red, 0x12);
        assert_eq!(emphasis.style.color.green, 0x34);
        assert_eq!(emphasis.style.color.blue, 0x56);
        let Some(Block::Image(image)) = section.blocks.get(1) else {
            panic!("expected an image block");
        };
        assert_eq!(image.style.width, Some(ImageLength::Fraction(0.8)));
        assert_eq!(image.style.max_width, Some(ImageLength::Pixels(420.0)));
        assert_eq!(image.style.max_height, Some(ImageLength::Fraction(0.6)));
    }

    #[test]
    fn preserves_alignment_from_a_sole_block_inline_wrapper() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                .signature { display: block; text-align: right; }
            </style></head>
            <body>
                <p><span><span class="signature">Visual memo no. 100</span></span></p>
                <p>Following prose</p>
            </body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let blocks = all_text_blocks(&section);

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].style.align, TextAlignment::End);
        assert_eq!(blocks[0].style.authored_alignment, Some(TextAlignment::End));
        assert_eq!(blocks[1].style.align, TextAlignment::Start);
        assert_eq!(blocks[1].style.authored_alignment, None);
    }

    #[test]
    fn table_cells_record_authored_alignment_and_leave_unspecified_cells_unset() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                .left { text-align: left; }
                .right { text-align: right; }
            </style></head>
            <body><table><tr>
                <td><p class="left">Left paragraph</p></td>
                <td class="right">Right cell</td>
                <td>Default cell</td>
            </tr></table></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let [Block::Table(table)] = section.blocks.as_slice() else {
            panic!("expected one table");
        };
        let [left, right, default] = table.rows[0].cells.as_slice() else {
            panic!("expected three cells");
        };

        assert_eq!(left.authored_alignment, Some(TextAlignment::Start));
        assert_eq!(right.authored_alignment, Some(TextAlignment::End));
        assert_eq!(default.authored_alignment, None);
    }

    #[test]
    fn table_cells_keep_nested_list_paragraphs_on_separate_lines() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <table><tr><td><div>
                <p class="bullet">• First item</p>
                <p class="bullet">• Second item</p>
                <p class="bullet">• Third item</p>
            </div></td></tr></table>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let [Block::Table(table)] = section.blocks.as_slice() else {
            panic!("expected one table");
        };
        let content = &table.rows[0].cells[0].text.content;
        let breaks = content
            .iter()
            .filter(|inline| matches!(inline, Inline::Break))
            .count();
        let lines = content
            .iter()
            .map(|inline| match inline {
                Inline::Text(run) => run.text.as_str(),
                Inline::Break => "\n",
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) => "",
            })
            .collect::<String>();

        assert_eq!(breaks, 2);
        assert_eq!(lines, "• First item\n• Second item\n• Third item");
    }

    #[test]
    fn table_data_cells_in_header_groups_and_with_header_roles_keep_their_alignment() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = parse_section(
            "<html><body><table><thead><tr><td>Header</td><td>Value</td></tr></thead>
             <tbody><tr><td role='rowheader'>Row heading</td><td>123</td></tr></tbody></table></body></html>",
            &descriptor,
            |_| None,
        ).unwrap();
        let [Block::Table(table)] = section.blocks.as_slice() else { panic!("expected table"); };
        assert!(!table.rows[0].cells[0].header, "preserve existing header styling");
        assert!(table.rows[0].cells.iter().all(|cell| cell.text.style.keep_table_alignment));
        assert!(table.rows[1].cells[0].text.style.keep_table_alignment);
        assert!(!table.rows[1].cells[1].text.style.keep_table_alignment);
    }

    #[test]
    fn table_cells_retain_image_only_and_block_images_in_authored_order() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>img { display: block; width: 100%; }</style></head>
            <body><table><tr>
                <td/>
                <td><div><img src="images/cleanser.png" alt="Cleanser"/></div></td>
                <td colspan="2"><img src="images/serum.png" alt="Serum"/></td>
                <td><p>Before</p><div><img src="images/sunscreen.png"/></div><p>After</p></td>
            </tr></table><img src="images/figure.png"/></body>
        </html>"#;
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        let [Block::Table(table), Block::Image(figure)] = section.blocks.as_slice() else {
            panic!("cell images should stay inside the table, with the following figure separate");
        };
        assert!(table.rows[0].cells[0].text.content.is_empty());
        for (index, name) in [(1, "cleanser"), (2, "serum")] {
            let [Inline::Image(image)] = table.rows[0].cells[index].text.content.as_slice() else {
                panic!("image-only cells must retain their image");
            };
            assert_eq!(image.image.href.path(), format!("OPS/images/{name}.png"));
            assert_eq!(image.image.style.width, Some(ImageLength::Fraction(1.0)));
            assert!(image.intrinsic_sizing);
        }
        assert_eq!(table.rows[0].cells[2].column_span, 2);
        let mixed = &table.rows[0].cells[3].text.content;
        assert!(matches!(
            mixed.as_slice(),
            [
                Inline::Text(_),
                Inline::Break,
                Inline::Image(_),
                Inline::Break,
                Inline::Text(_)
            ]
        ));
        assert_eq!(figure.href.path(), "OPS/images/figure.png");
    }

    #[test]
    fn preserves_superscript_and_subscript_baselines() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>.css-super { vertical-align: super; font-size: 80%; }</style></head>
            <body><p>read.<a href="notes.xhtml#note-4"><sup>4</sup></a>
                H<sub>2</sub>O <span class="css-super">5</span></p></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(block)] = section.blocks.as_slice() else {
            panic!("expected one text block");
        };
        let styled = block
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some((run.text.trim(), run.style)),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(styled.iter().any(|(text, style)| {
            *text == "4"
                && style.baseline == TextBaseline::Superscript
                && (style.size_scale - 0.75).abs() < 0.001
        }));
        assert!(styled.iter().any(|(text, style)| {
            *text == "2"
                && style.baseline == TextBaseline::Subscript
                && (style.size_scale - 0.75).abs() < 0.001
        }));
        assert!(styled.iter().any(|(text, style)| {
            *text == "5"
                && style.baseline == TextBaseline::Superscript
                && (style.size_scale - 0.8).abs() < 0.001
        }));
    }

    #[test]
    fn preserves_non_breaking_spaces_while_collapsing_html_whitespace() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>2015年，Dark&#160;Reading
                报道</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let Block::Text(paragraph) = &section.blocks[0] else {
            panic!("expected paragraph");
        };
        let text = paragraph
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<String>();
        assert_eq!(text, "2015年，Dark\u{00a0}Reading 报道");
    }

    #[test]
    fn classifies_only_supported_inline_footnote_classes() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Body<span class="footnote">First note</span>
                <span class="minor footnote1">Second note</span>
                <span class="footnote2">Block-style note</span></p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(block)] = section.blocks.as_slice() else {
            panic!("expected one text block");
        };
        let roles = block
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some((run.text.trim(), run.style.inline_role)),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(roles.contains(&("First note", InlineRole::Footnote)));
        assert!(roles.contains(&("Second note", InlineRole::Footnote)));
        assert!(roles.contains(&("Block-style note", InlineRole::Normal)));
    }

    #[test]
    fn classifies_explicit_epub_footnote_links_without_superscript() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"
            xmlns:epub="http://www.idpf.org/2007/ops"><body>
            <p>Body<a id="ref-1" href="#note-1" epub:type="noteref">[1]</a></p>
            <aside epub:type="footnote"><p><a id="note-1" href="#ref-1"
                role="doc-backlink">[1]</a>Definition</p></aside>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let runs = all_text_blocks(&section)
            .into_iter()
            .map(|block| &block.content)
            .flatten()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(runs.iter().any(|run| {
            run.text == "[1]"
                && run.style.baseline == TextBaseline::Normal
                && run.style.link_role == LinkRole::FootnoteReference
        }));
        assert!(runs.iter().any(|run| {
            run.text == "[1]"
                && run.style.baseline == TextBaseline::Normal
                && run.style.link_role == LinkRole::FootnoteBacklink
        }));
    }

    #[test]
    fn parses_image_noteref_and_marks_unlinked_epub_footnote_definition() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("EPUB/xhtml/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"
            xmlns:epub="http://www.idpf.org/2007/ops"><body>
            <aside epub:type="footnote" id="footnote-18-20">
                <ol class="duokan-footnote-content">
                    <li class="duokan-footnote-item">国际知名的演说家、作家。——译者注</li>
                </ol>
            </aside>
            <p>——齐格·金克拉（Zig Ziglar）网站&#160;
                <sup><a epub:type="noteref" href="#footnote-18-20"> <img
                src="../images/image_010.png"
                alt="国际知名的演说家、作家。——译者注"
                zy-footnote="国际知名的演说家、作家。——译者注"
                class="epub-footnote"/></a></sup>以及其他网站</p>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert!(
            !section
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Image(_)))
        );

        let definition = all_text_blocks(&section)
            .into_iter()
            .find(|block| block.kind == TextBlockKind::FootnoteDefinition)
            .expect("semantic footnote definition");
        assert!(definition.content.iter().any(|inline| {
            matches!(inline, Inline::Text(run) if run.text.contains("国际知名的演说家"))
        }));

        let reference = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(&block.content),
                _ => None,
            })
            .flatten()
            .find_map(|inline| match inline {
                Inline::Text(run) if run.style.link_role == LinkRole::FootnoteReference => {
                    Some(run)
                }
                Inline::Text(_)
                | Inline::Ruby(_)
                | Inline::Math(_)
                | Inline::Image(_)
                | Inline::Break => None,
            })
            .expect("image-backed footnote reference");
        assert_eq!(reference.text, "译");
        assert_eq!(reference.style.baseline, TextBaseline::Superscript);
        assert_eq!(
            reference.link.as_ref().and_then(PublicationUrl::fragment),
            Some("footnote-18-20")
        );
        let paragraph_text = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) if block.kind == TextBlockKind::Paragraph => Some(block),
                _ => None,
            })
            .flat_map(|block| &block.content)
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<String>();
        assert!(paragraph_text.contains("网站译以及"));
    }

    #[test]
    fn classifies_legacy_reciprocal_bracketed_footnotes() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Authored prose.<a id="q0d3" href="#h0d3">【3】</a></p>
            <p><a id="h0d3" href="#q0d3">【3】</a>Footnote definition.</p>
            <p>Ordinary <a href="#section">[section]</a> link.</p>
            <h2 id="section">Section</h2>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let runs = all_text_blocks(&section)
            .into_iter()
            .map(|block| &block.content)
            .flatten()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(runs.iter().any(|run| {
            run.text == "【3】" && run.style.link_role == LinkRole::FootnoteReference
        }));
        assert!(runs.iter().any(|run| {
            run.text == "【3】" && run.style.link_role == LinkRole::FootnoteBacklink
        }));
        assert!(
            runs.iter()
                .any(|run| { run.text == "[section]" && run.style.link_role == LinkRole::Normal })
        );
    }

    #[test]
    fn classifies_reciprocal_footnote_with_target_on_container() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Authored prose.<a id="ref-5" href="#note-5"><sup>[5]</sup></a></p>
            <div id="note-5"><p><a href="#ref-5"><sup>[5] </sup></a>Definition.</p></div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let runs = all_text_blocks(&section)
            .into_iter()
            .map(|block| &block.content)
            .flatten()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(runs.iter().any(|run| {
            run.text.trim() == "[5]" && run.style.link_role == LinkRole::FootnoteReference
        }));
        assert!(runs.iter().any(|run| {
            run.text.trim() == "[5]" && run.style.link_role == LinkRole::FootnoteBacklink
        }));
    }

    #[test]
    fn classifies_reciprocal_footnote_with_split_reference_anchor() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Authored prose.<a id="ref-1"/><a href="#note-1"><sup>*</sup></a></p>
            <div><p id="note-1"><a href="#ref-1"><sup>*</sup></a>Footnote definition.</p></div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let runs = all_text_blocks(&section)
            .into_iter()
            .flat_map(|block| &block.content)
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();

        assert!(
            runs.iter().any(|run| {
                run.text == "*" && run.style.link_role == LinkRole::FootnoteReference
            })
        );
        assert!(
            runs.iter().any(|run| {
                run.text == "*" && run.style.link_role == LinkRole::FootnoteBacklink
            })
        );
        assert!(section.blocks.iter().any(|block| matches!(
            block,
            Block::Note(note) if note.kind == NoteBlockKind::Definition
        )));
    }

    #[test]
    fn classifies_footnotes_with_separate_empty_anchors_on_both_sides() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html><body>
            <p>First reference<a id="w1"/><a href="chapter.xhtml#m1"><sup>[1]</sup></a>.</p>
            <p>Second reference<a id="w2"/> <a href="#m2"><sup>[2]</sup></a>.</p>
            <p>Third reference<a id="w3"/><a href="#m3"><sup>[3]</sup></a>.</p>
            <hr/>
            <p class="note"><a id="m1"/><a href="chapter.xhtml#w1">[1]</a> First note.</p>
            <p class="note"><a id="m2"/> <a href="#w2">[2]</a> Second <i>note</i>.</p>
            <p class="note"><a id="m3"/><a href="#w3">[3]</a> Third note.</p>
            <p class="note">[4] Ordinary unlinked text.</p>
            <p><a id="unrelated"/> Intervening prose <a href="#w1">[1]</a>.</p>
        </body></html>"##;
        let section = parse_section(xml, &descriptor, |_| None).unwrap();
        assert_eq!(
            section
                .blocks
                .iter()
                .filter(|block| block.is_footnote_definition())
                .count(),
            3
        );
        let blocks = all_text_blocks(&section);
        let runs = blocks
            .iter()
            .flat_map(|block| &block.content)
            .filter_map(|inline| {
                if let Inline::Text(run) = inline {
                    Some(run)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(
            runs.iter()
                .filter(|run| run.style.link_role == LinkRole::FootnoteReference)
                .count(),
            3
        );
        assert_eq!(
            runs.iter()
                .filter(|run| run.style.link_role == LinkRole::FootnoteBacklink)
                .count(),
            3
        );
        assert!(section.blocks.iter().any(|block| matches!(block, Block::Text(text) if text.content.iter().any(|inline| matches!(inline, Inline::Text(run) if run.text.contains("Ordinary unlinked"))) && !block.is_footnote_definition())));
    }

    #[test]
    fn split_heading_reference_hides_an_image_bearing_footnote() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <h1>12<br/>Lucy to LuLu to Rose<a id="ref-1"/><a href="#note-1"><sup>*</sup></a></h1>
            <p>Chapter content.</p>
            <div><p id="note-1"><a href="#ref-1"><sup>*</sup></a>Footnote text.<br/>
                <img alt="" src="images/diagram.jpg"/></p></div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| None).unwrap();

        assert!(section.blocks.iter().any(|block| matches!(
            block,
            Block::Note(note) if note.kind == NoteBlockKind::Definition
        )));
    }

    #[test]
    fn groups_multiblock_implicit_footnote_definitions() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Body<a id="ref-1" href="#note-1">1</a>
                and more<a id="ref-2" href="#note-2">2</a>.</p>
            <div class="footnotes">
                <p id="note-1"><a href="#ref-1">1.</a> First definition.</p>
                <p>Continuation of the first definition.</p>
                <p id="note-2"><a href="#ref-2">2.</a> Second definition.</p>
            </div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let notes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Note(note) if note.kind == NoteBlockKind::Definition => Some(note),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(notes.len(), 2);
        assert!(note_text(notes[0]).contains("First definition"));
        assert!(note_text(notes[0]).contains("Continuation of the first definition"));
        assert!(!note_text(notes[0]).contains("Second definition"));
        assert!(note_text(notes[1]).contains("Second definition"));
    }

    #[test]
    fn groups_a_local_notes_suffix_without_reclassifying_a_plain_note_callout() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <div class="note"><p>An ordinary editorial callout.</p></div>
            <h2>Notes</h2>
            <p id="note-1"><a href="chapter.xhtml#ref-1">1.</a> First note.</p>
            <p>Continuation of the first note.</p>
            <p id="note-2"><a href="chapter.xhtml#ref-2">2.</a> Second note.</p>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert!(matches!(section.blocks.first(), Some(Block::Text(_))));
        let notes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Note(note) if note.kind == NoteBlockKind::Section => Some(note),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(notes.len(), 3);
        assert_eq!(note_text(notes[0]).trim(), "Notes");
        assert!(note_text(notes[1]).contains("First note"));
        assert!(note_text(notes[1]).contains("Continuation of the first note"));
        assert!(!note_text(notes[1]).contains("Second note"));
        assert!(note_text(notes[2]).contains("Second note"));
    }

    #[test]
    fn splits_a_paragraph_titled_notes_suffix_inside_a_large_body_container() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("text/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <div class="calibre1">
                <h3>第二章</h3>
                <p>正文内容。<a id="q2d1" href="#h2d1">【1】</a></p>
                <p><b>注释：</b></p>
                <p id="note-row"><a id="h2d1" href="#q2d1">【1】</a>第一条注释。</p>
                <p>第一条注释的续段。</p>
            </div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let body_text = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(text_block_text(block)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        let notes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Note(note) if note.kind == NoteBlockKind::Section => Some(note),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(body_text.contains("第二章"));
        assert!(body_text.contains("正文内容"));
        assert_eq!(notes.len(), 2);
        assert_eq!(note_text(notes[0]).trim(), "注释：");
        assert!(note_text(notes[1]).contains("第一条注释"));
        assert!(note_text(notes[1]).contains("第一条注释的续段"));
        assert!(!note_text(notes[1]).contains("正文内容"));
    }

    #[test]
    fn whole_section_hint_groups_container_anchored_multiblock_notes() {
        let descriptor = SpineItem {
            id: SpineItemId::new("notes").unwrap(),
            href: PublicationUrl::parse("OPS/notes.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p class="book-title">Notes</p>
            <h2>Chapter One</h2>
            <p id="note-1"><a href="chapter.xhtml#ref-1">1.</a> First note.</p>
            <p class="indent">A second paragraph in the first note.</p>
            <p id="note-2"><a href="chapter.xhtml#ref-2">2.</a> Second note.</p>
        </body></html>"##;

        let section = parse_section_with_hints_and_image_classifier(
            xml,
            &descriptor,
            |_| unreachable!(),
            |_| false,
            SectionParseHints {
                note_section: true,
                ..SectionParseHints::default()
            },
        )
        .unwrap();
        assert!(
            section
                .blocks
                .iter()
                .all(|block| matches!(block, Block::Note(_)))
        );
        let notes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Note(note) => Some(note),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(notes.len(), 4);
        assert!(note_text(notes[2]).contains("First note"));
        assert!(note_text(notes[2]).contains("A second paragraph in the first note"));
        assert!(!note_text(notes[2]).contains("Second note"));
        assert!(note_text(notes[3]).contains("Second note"));
    }

    #[test]
    fn preserves_margins_from_an_image_only_block_container() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                p.IMG { margin-top: 25px; margin-bottom: 10px; text-align: center; }
            </style></head>
            <body><p class="IMG"><a id="figure"/><img src="images/chart.png"/></p></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Image(image)] = section.blocks.as_slice() else {
            panic!("expected only the image block");
        };

        assert_close(image.style.margin_before, 25.0);
        assert_close(image.style.margin_after, 10.0);
    }

    #[test]
    fn keeps_em_sized_presentation_images_inline_with_heading_text() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OEBPS/xhtml/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                img.height_1em { height: 1em; vertical-align: middle; margin-right: .25em; }
            </style></head>
            <body><h2><img alt="" class="height_1em" role="presentation"
                src="../images/chapter-icon.jpg"/>Why Goal Setting Is Broken</h2></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(heading)] = section.blocks.as_slice() else {
            panic!("expected one heading block with no standalone image");
        };
        assert!(matches!(heading.kind, TextBlockKind::Heading(2)));
        let [Inline::Image(image), Inline::Text(text)] = heading.content.as_slice() else {
            panic!("expected the chapter icon before the heading text");
        };
        assert_eq!(image.image.href.path(), "OEBPS/images/chapter-icon.jpg");
        assert!(image.presentation);
        assert!(!image.intrinsic_sizing);
        assert_eq!(image.vertical_align, InlineImageAlignment::Middle);
        assert_close(image.size_scale, text.style.size_scale);
        assert_eq!(text.text, "Why Goal Setting Is Broken");
    }

    #[test]
    fn keeps_formula_rasters_inline_by_text_context_not_class_or_alt() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>img.block { vertical-align: middle; }</style></head>
            <body><p class="para">Compare <img class="block" alt="Image"
                src="images/pv.jpg"/> versus <img class="block" alt="Image"
                src="images/nv.jpg"/> today.</p></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(paragraph)] = section.blocks.as_slice() else {
            panic!("expected formula rasters to remain in one text block");
        };
        assert_eq!(paragraph.content.len(), 5);
        let inline_images = paragraph
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Image(image) => Some(image.as_ref()),
                Inline::Ruby(_) | Inline::Text(_) | Inline::Math(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(inline_images.len(), 2);
        assert!(inline_images.iter().all(|image| image.intrinsic_sizing));
        assert!(
            inline_images
                .iter()
                .all(|image| image.vertical_align == InlineImageAlignment::Middle)
        );
        assert_eq!(inline_images[0].image.alt, "Image");
        assert_eq!(inline_images[0].image.href.path(), "OPS/images/pv.jpg");
        assert_eq!(inline_images[1].image.href.path(), "OPS/images/nv.jpg");
    }

    #[test]
    fn preserves_inherited_language_and_hyphenation_policy() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en-US">
            <head><style>.manual { hyphens: manual; }</style></head>
            <body><p>American <span lang="en-GB">British</span>
                <span class="manual">manual</span> <span lang="fr">français</span></p></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(paragraph)] = section.blocks.as_slice() else {
            panic!("expected one language-bearing paragraph");
        };
        let runs = paragraph
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();
        let run = |needle: &str| {
            runs.iter()
                .copied()
                .find(|run| run.text.contains(needle))
                .unwrap()
        };
        assert_eq!(run("American").style.language, TextLanguage::EnglishUs);
        assert_eq!(run("British").style.language, TextLanguage::EnglishGb);
        assert_eq!(run("manual").style.hyphenation, HyphenationMode::Manual);
        assert_eq!(run("français").style.language, TextLanguage::French);
    }

    #[test]
    fn keeps_short_image_only_equations_as_blocks() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p class="image"><img alt="Equation" height="17" width="255"
                src="images/display-equation.jpg"/></p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Image(image)] = section.blocks.as_slice() else {
            panic!("expected an image-only equation to remain a block");
        };
        assert_eq!(image.href.path(), "OPS/images/display-equation.jpg");
        assert_eq!(image.style.height, Some(ImageLength::Pixels(17.0)));
        assert_eq!(image.style.width, Some(ImageLength::Pixels(255.0)));
    }

    #[test]
    fn parses_figure_image_and_caption_as_one_semantic_block() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <figure id="figure-1" class="image">
                <img alt="Leaf detail" src="images/leaf.jpg"/>
                <figcaption><p class="caption"><strong>Figure 1.</strong> New growth.</p></figcaption>
            </figure>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Figure(figure)] = section.blocks.as_slice() else {
            panic!("expected one semantic figure block");
        };
        assert_eq!(figure.images.len(), 1);
        assert_eq!(figure.images[0].href.path(), "OPS/images/leaf.jpg");
        assert_eq!(figure.images[0].alt, "Leaf detail");
        assert_eq!(figure.captions.len(), 1);
        assert_eq!(figure.captions[0].kind, TextBlockKind::Caption);
        assert_eq!(figure.caption_position, CaptionPosition::After);
        let caption_text = figure.captions[0]
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<String>();
        assert_eq!(caption_text, "Figure 1. New growth.");
        let Inline::Text(label) = &figure.captions[0].content[0] else {
            panic!("expected a caption label");
        };
        assert!(label.style.bold);
        assert_eq!(figure.source, figure.images[0].source);
        assert_eq!(
            section.anchors[0].source,
            figure.source.clone().unwrap().start
        );
    }

    #[test]
    fn preserves_caption_before_image_and_captionless_figures() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <figure><figcaption>Before</figcaption><img src="images/a.jpg"/></figure>
            <figure><img src="images/b.jpg"/></figure>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Figure(before), Block::Figure(captionless)] = section.blocks.as_slice() else {
            panic!("expected two figure blocks");
        };
        assert_eq!(before.caption_position, CaptionPosition::Before);
        assert_eq!(before.captions.len(), 1);
        assert!(captionless.captions.is_empty());
    }

    #[test]
    fn marks_adjacent_semantic_and_numbered_paragraphs_as_inferred_captions() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div>
            <p class="IMG"><a id="leaf"/><img src="images/leaf.jpg"/></p>
            <p role="caption">A leaf without a numbered label.</p>
            <div class="calibre21"><img src="images/chart.jpg"/></div>
            <p class="calibre7"><span>▲图6-5 实战中的图表</span></p>
            <img src="images/direct.jpg"/>
            <p>Figure 2-1. A directly adjacent image caption.</p>
            <p>Ordinary body text.</p>
        </div></body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [
            Block::Image(_),
            Block::Text(class_caption),
            Block::Image(_),
            Block::Text(label_caption),
            Block::Image(_),
            Block::Text(direct_caption),
            Block::Text(body),
        ] = section.blocks.as_slice()
        else {
            panic!("expected adjacent images, inferred captions, and body text");
        };
        assert_eq!(class_caption.kind, TextBlockKind::Caption);
        assert_eq!(label_caption.kind, TextBlockKind::Caption);
        assert_eq!(direct_caption.kind, TextBlockKind::Caption);
        assert_eq!(body.kind, TextBlockKind::Paragraph);
        assert_eq!(
            text_block_text(class_caption),
            "A leaf without a numbered label."
        );
        assert_eq!(text_block_text(label_caption), "▲图6-5 实战中的图表");
    }

    #[test]
    fn captions_keep_inline_symbols_but_do_not_absorb_block_images() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html><head><style>.symbol{display:inline;width:1em}.standalone{display:block}</style></head><body>
        <div><img src="main.jpg"/><p id="caption" style="text-align:center">图十三　洗脚大会。<img class="symbol" src="symbol.png"/>出处说明。</p></div>
        <img src="next.jpg"/><p>图十四　说明。<img class="standalone" src="other.jpg"/>另一幅图。</p>
        <figure><img src="explicit.jpg"/><figcaption>Explicit caption <img class="symbol" src="symbol.png"/> end.</figcaption></figure>
        </body></html>"#;
        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let caption = section
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::Text(text) if text.kind == TextBlockKind::Caption => Some(text),
                _ => None,
            })
            .unwrap();
        assert_eq!(text_block_text(caption), "图十三　洗脚大会。出处说明。");
        assert_eq!(
            caption
                .content
                .iter()
                .filter(|inline| matches!(inline, Inline::Image(_)))
                .count(),
            1
        );
        assert!(
            section
                .anchors
                .iter()
                .any(|anchor| anchor.fragment == "caption")
        );
        assert!(section.blocks.iter().any(
            |block| matches!(block, Block::Image(image) if image.href.path().ends_with("other.jpg"))
        ));
        let figure = section
            .blocks
            .iter()
            .find_map(|block| {
                if let Block::Figure(figure) = block {
                    Some(figure)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(figure.images.len(), 1);
        assert_eq!(
            figure.captions[0]
                .content
                .iter()
                .filter(|inline| matches!(inline, Inline::Image(_)))
                .count(),
            1
        );
    }

    #[test]
    fn leaves_unnumbered_figure_references_and_nonadjacent_labels_as_paragraphs() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p><img src="images/a.jpg"/></p>
            <p>Figure shows the ordinary workflow.</p>
            <p><img src="images/b.jpg"/></p>
            <hr/>
            <p>Figure 2. This label is not adjacent to its image.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let text = all_text_blocks(&section);
        assert_eq!(text.len(), 2);
        assert!(
            text.iter()
                .all(|block| block.kind == TextBlockKind::Paragraph)
        );
    }

    #[test]
    fn visible_toc_navigation_preserves_each_authored_block() {
        let descriptor = SpineItem {
            id: SpineItemId::new("contents").unwrap(),
            href: PublicationUrl::parse("OPS/toc.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"
            xmlns:epub="http://www.idpf.org/2007/ops">
            <head><style>.toc-chap { margin-left: 2em; }</style></head>
            <body><nav epub:type="toc">
                <h2>Contents</h2>
                <p class="toc-part">I. Caring for Your Collection</p>
                <p class="toc-chap"><strong>1.</strong> The New Plant Collector</p>
                <p class="toc-chap"><strong>2.</strong> Light: Make It Make Sense</p>
            </nav></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert_eq!(section.blocks.len(), 4);
        let block_texts = section
            .blocks
            .iter()
            .map(|block| match block {
                Block::Text(block) => block
                    .content
                    .iter()
                    .filter_map(|inline| match inline {
                        Inline::Text(run) => Some(run.text.as_str()),
                        Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => {
                            None
                        }
                    })
                    .collect::<String>(),
                _ => panic!("expected only text blocks"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            block_texts,
            [
                "Contents",
                "I. Caring for Your Collection",
                "1. The New Plant Collector",
                "2. Light: Make It Make Sense",
            ]
        );
        let Block::Text(first_chapter) = &section.blocks[2] else {
            panic!("expected a chapter text block");
        };
        assert_close(first_chapter.style.margin_start, 32.0);
        let Inline::Text(number) = &first_chapter.content[0] else {
            panic!("expected a styled chapter number");
        };
        assert!(number.style.bold);
    }

    #[test]
    fn navigation_metadata_is_suppressed_without_flattening_fallback() {
        let descriptor = SpineItem {
            id: SpineItemId::new("navigation").unwrap(),
            href: PublicationUrl::parse("OPS/nav.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: false,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"
            xmlns:epub="http://www.idpf.org/2007/ops">
            <head><style>.hidden { display: none; }</style></head><body>
                <nav epub:type="landmarks"><ol><li>Guide</li></ol></nav>
                <nav role="doc-pagelist"><ol><li>1</li></ol></nav>
                <nav epub:type="toc" class="hidden"><ol><li>Hidden contents</li></ol></nav>
            </body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert!(section.blocks.is_empty());
    }

    #[test]
    fn explicit_enumerator_paragraph_becomes_a_semantic_list_item() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p class="bullet"><span class="enumerator">•</span> A semantic item</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(item)] = section.blocks.as_slice() else {
            panic!("expected one text block");
        };
        assert_eq!(
            item.kind,
            TextBlockKind::ListItem {
                ordered: false,
                ordinal: 1,
                depth: 0,
                marker_visible: true,
            }
        );
        let text = item
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<String>();
        assert_eq!(text, "A semantic item");
    }

    #[test]
    fn explicit_enumerator_paragraphs_recover_css_indent_hierarchy() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                .bullet { margin-left: 2.5em; }
                .bulletind { margin-left: 3.9em; }
                .bulletind1 { margin-left: 5.5em; }
                .bulletind2 { margin-left: 6.9em; }
            </style></head><body>
            <p class="bullet"><span class="enumerator">•</span> Parent</p>
            <p class="bulletind"><span class="enumerator">•</span> Child</p>
            <p class="bulletind1"><span class="enumerator">•</span> Grandchild</p>
            <p class="bulletind2"><span class="enumerator">•</span> Great-grandchild</p>
            <p class="bulletind"><span class="enumerator">•</span> Second child</p>
            <p class="bullet"><span class="enumerator">•</span> Second parent</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let depths = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(TextBlock {
                    kind: TextBlockKind::ListItem { depth, .. },
                    ..
                }) => Some(*depth),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(depths, [0, 1, 2, 3, 1, 0]);
    }

    #[test]
    fn css_hanging_paragraph_recovers_a_markerless_nested_list_item() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><style>
                .parent { margin-left: 1.2em; text-indent: -1.8em; }
                .child { margin-left: 4.7em; text-indent: -1.1em; }
            </style></head><body>
            <p class="parent"><span class="enumerator">»</span> Parent one</p>
            <p class="child">Child one without its own marker</p>
            <p class="child">Child two without its own marker</p>
            <p class="parent"><span class="enumerator">»</span> Parent two</p>
            <p class="child">Child three without its own marker</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let items = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(items.len(), 5);
        assert_eq!(
            items
                .iter()
                .map(|item| match item.kind {
                    TextBlockKind::ListItem {
                        depth,
                        marker_visible,
                        ..
                    } => (depth, marker_visible),
                    _ => panic!("expected a recovered list item"),
                })
                .collect::<Vec<_>>(),
            [(0, true), (1, false), (1, false), (0, true), (1, false)]
        );
        assert_close(items[1].style.margin_start, 75.2);
        assert_close(items[1].style.indent, 0.0);
    }

    #[test]
    fn nested_html_lists_keep_each_item_and_its_depth() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <ul>
                <li>Parent<ul><li>Child<ol><li>Grandchild</li></ol></li></ul></li>
                <li>Sibling</li>
            </ul>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let items = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(
                    item @ TextBlock {
                        kind: TextBlockKind::ListItem { .. },
                        ..
                    },
                ) => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>();
        let kinds = items.iter().map(|item| item.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                TextBlockKind::ListItem {
                    ordered: false,
                    ordinal: 1,
                    depth: 0,
                    marker_visible: true,
                },
                TextBlockKind::ListItem {
                    ordered: false,
                    ordinal: 1,
                    depth: 1,
                    marker_visible: true,
                },
                TextBlockKind::ListItem {
                    ordered: true,
                    ordinal: 1,
                    depth: 2,
                    marker_visible: true,
                },
                TextBlockKind::ListItem {
                    ordered: false,
                    ordinal: 2,
                    depth: 0,
                    marker_visible: true,
                },
            ]
        );
        let texts = items
            .iter()
            .map(|item| {
                item.content
                    .iter()
                    .filter_map(|inline| match inline {
                        Inline::Text(run) => Some(run.text.as_str()),
                        Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => {
                            None
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert_eq!(texts, ["Parent", "Child", "Grandchild", "Sibling"]);
    }

    #[test]
    fn parses_svg_image_href_as_an_image_block() {
        let descriptor = SpineItem {
            id: SpineItemId::new("cover").unwrap(),
            href: PublicationUrl::parse("OPS/titlepage.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <body><svg xmlns="http://www.w3.org/2000/svg"
                xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 622 910">
                <image width="622" height="910" xlink:href="images/cover.jpeg"/>
            </svg></body>
        </html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let Some(Block::Image(image)) = section.blocks.first() else {
            panic!("expected an SVG image block");
        };
        assert_eq!(image.href.path(), "OPS/images/cover.jpeg");
        assert_eq!(image.style.width, Some(ImageLength::Pixels(622.0)));
        assert_eq!(image.style.height, Some(ImageLength::Pixels(910.0)));
    }

    #[test]
    fn preserves_block_container_and_empty_element_fragment_anchors() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <a id="before-heading"></a>
            <div id="chapter-start"><h2 id="heading">Heading</h2></div>
            <p>Text <span id="inside-paragraph">target</span></p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let anchors = section
            .anchors
            .iter()
            .map(|anchor| (anchor.fragment.as_str(), anchor.source.node.as_str()))
            .collect::<HashMap<_, _>>();
        assert_eq!(anchors.get("before-heading"), Some(&"n0"));
        assert_eq!(anchors.get("chapter-start"), Some(&"n0"));
        assert_eq!(anchors.get("heading"), Some(&"n0"));
        assert_eq!(anchors.get("inside-paragraph"), Some(&"n1"));
    }

    #[test]
    fn parses_nested_generic_block_containers_without_flattening_or_duplication() {
        let descriptor = SpineItem {
            id: SpineItemId::new("contents").unwrap(),
            href: PublicationUrl::parse("Text/contents.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <div id="title">目录</div>
            <div id="chapter"><a id="chapter-link">第一章</a>
                <div id="item"><a id="item-link">◎故事的力量</a></div>
            </div>
            <div id="mixed">开头<p id="paragraph">正文</p>结尾</div>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let texts = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(
                    block
                        .content
                        .iter()
                        .filter_map(|inline| match inline {
                            Inline::Text(run) => Some(run.text.as_str()),
                            Inline::Ruby(_)
                            | Inline::Math(_)
                            | Inline::Image(_)
                            | Inline::Break => None,
                        })
                        .collect::<String>(),
                ),
                Block::Table(_)
                | Block::Quote(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            texts,
            ["目录", "第一章", "◎故事的力量", "开头", "正文", "结尾"]
        );

        let anchors = section
            .anchors
            .iter()
            .map(|anchor| (anchor.fragment.as_str(), anchor.source.node.as_str()))
            .collect::<HashMap<_, _>>();
        assert_eq!(anchors.get("title"), Some(&"n0"));
        assert_eq!(anchors.get("chapter"), Some(&"n1"));
        assert_eq!(anchors.get("chapter-link"), Some(&"n1"));
        assert_eq!(anchors.get("item"), Some(&"n2"));
        assert_eq!(anchors.get("item-link"), Some(&"n2"));
        assert_eq!(anchors.get("mixed"), Some(&"n3"));
        assert_eq!(anchors.get("paragraph"), Some(&"n4"));
    }

    #[test]
    fn preserves_images_wrapped_by_inline_elements_in_block_containers() {
        let descriptor = SpineItem {
            id: SpineItemId::new("plates").unwrap(),
            href: PublicationUrl::parse("OPS/text/plates.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div>
            <h3>Plates</h3>
            <div><a id="plate-one"><img src="../images/one.jpeg"/></a></div>
            <div><span><a id="plate-two"><img src="../images/two.jpeg"/></a></span></div>
        </div></body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let images = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image(image) => Some(image.href.path()),
                Block::Text(_)
                | Block::Quote(_)
                | Block::Table(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(images, ["OPS/images/one.jpeg", "OPS/images/two.jpeg"]);
        assert!(
            section
                .anchors
                .iter()
                .any(|anchor| anchor.fragment == "plate-one")
        );
        assert!(
            section
                .anchors
                .iter()
                .any(|anchor| anchor.fragment == "plate-two")
        );
    }

    #[test]
    fn keeps_definition_list_entries_as_separate_blocks() {
        let descriptor = SpineItem {
            id: SpineItemId::new("contents").unwrap(),
            href: PublicationUrl::parse("OPS/text/contents.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            dl { margin: 1em 0 1em 10%; }
            dt { padding: 0 0 0 .5em; }
            dd { margin: 0 0 .4em 2.75em; }
        </style></head><body><div>
            <h3>目录</h3>
            <dl>
                <dt><a href="chapter.xhtml#one">第一章</a></dt>
                <dd><a href="chapter.xhtml#section">第一节</a></dd>
                <dt><a href="chapter.xhtml#two">第二章</a></dt>
            </dl>
        </div></body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let texts = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(
                    block
                        .content
                        .iter()
                        .filter_map(|inline| match inline {
                            Inline::Text(run) => Some(run.text.as_str()),
                            Inline::Ruby(_)
                            | Inline::Math(_)
                            | Inline::Image(_)
                            | Inline::Break => None,
                        })
                        .collect::<String>(),
                ),
                Block::Quote(_)
                | Block::Table(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(texts, ["目录", "第一章", "第一节", "第二章"]);
        let kinds = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block.kind),
                Block::Quote(_)
                | Block::Table(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                TextBlockKind::Heading(3),
                TextBlockKind::DefinitionTerm { depth: 0 },
                TextBlockKind::DefinitionDescription { depth: 0 },
                TextBlockKind::DefinitionTerm { depth: 0 },
            ]
        );
        let styles = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block.style.clone()),
                Block::Quote(_)
                | Block::Table(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();
        assert_close(styles[1].margin_start, 8.0);
        assert_close(styles[1].margin_start_fraction, 0.1);
        assert_close(styles[2].margin_start, 44.0);
        assert_close(styles[2].margin_start_fraction, 0.1);
    }

    #[test]
    fn nested_definition_lists_preserve_roles_depth_and_reading_order() {
        let descriptor = SpineItem {
            id: SpineItemId::new("index").unwrap(),
            href: PublicationUrl::parse("OPS/index.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <dl>
                <dt>Markup language</dt>
                <dd>A notation for documents
                    <dl>
                        <dt>Abstract markup</dt>
                        <dd>Expresses structure</dd>
                    </dl>
                </dd>
                <dt>Media domain</dt>
                <dd>Controls presentation</dd>
            </dl>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let entries = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some((
                    block.kind,
                    block
                        .content
                        .iter()
                        .filter_map(|inline| match inline {
                            Inline::Text(run) => Some(run.text.as_str()),
                            Inline::Ruby(_)
                            | Inline::Math(_)
                            | Inline::Image(_)
                            | Inline::Break => None,
                        })
                        .collect::<String>(),
                )),
                Block::Quote(_)
                | Block::Table(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(
            entries,
            [
                (
                    TextBlockKind::DefinitionTerm { depth: 0 },
                    "Markup language".to_owned(),
                ),
                (
                    TextBlockKind::DefinitionDescription { depth: 0 },
                    "A notation for documents".to_owned(),
                ),
                (
                    TextBlockKind::DefinitionTerm { depth: 1 },
                    "Abstract markup".to_owned(),
                ),
                (
                    TextBlockKind::DefinitionDescription { depth: 1 },
                    "Expresses structure".to_owned(),
                ),
                (
                    TextBlockKind::DefinitionTerm { depth: 0 },
                    "Media domain".to_owned(),
                ),
                (
                    TextBlockKind::DefinitionDescription { depth: 0 },
                    "Controls presentation".to_owned(),
                ),
            ]
        );
    }

    #[test]
    fn escaped_list_markup_in_preformatted_code_is_not_parsed_as_a_list() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <pre>&lt;ol&gt;&lt;li&gt;Dogs&lt;/li&gt;&lt;/ol&gt;</pre>
            <ol><li>Dogs<ol><li>Spot</li></ol></li></ol>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let kinds = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(block) => Some(block.kind),
                Block::Quote(_)
                | Block::Table(_)
                | Block::Image(_)
                | Block::Figure(_)
                | Block::Note(_)
                | Block::Separator(_)
                | Block::LineBreak
                | Block::PageBreak => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                TextBlockKind::Preformatted,
                TextBlockKind::ListItem {
                    ordered: true,
                    ordinal: 1,
                    depth: 0,
                    marker_visible: true,
                },
                TextBlockKind::ListItem {
                    ordered: true,
                    ordinal: 1,
                    depth: 1,
                    marker_visible: true,
                },
            ]
        );
    }

    #[test]
    fn left_inset_and_right_aligned_attribution_need_no_font_or_decoration() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        for credit in ["An Author", "2026/09/14", "128.00"] {
            let xml = format!(
                "<html><body><p style='padding-left:0.5em'>Quoted <img src='symbol.png' style='height:1em;display:inline'/> text.</p><p style='padding-left:0.5em'>Second paragraph.</p><p style='text-align:right'>{credit}</p><p>Ordinary prose.</p></body></html>"
            );
            let section = parse_section(&xml, &descriptor, |_| None).unwrap();
            let Block::Quote(quote) = &section.blocks[0] else {
                panic!("expected attributed quote for {credit}");
            };
            assert_eq!(quote.body.len(), 2);
            assert_eq!(
                quote
                    .body
                    .iter()
                    .flat_map(|block| &block.content)
                    .filter(|inline| matches!(inline, Inline::Image(_)))
                    .count(),
                1
            );
            assert!(quote.source.is_some());
            assert!(
                quote
                    .attribution
                    .as_ref()
                    .unwrap()
                    .content
                    .iter()
                    .any(|inline| matches!(inline, Inline::Text(run) if run.text == credit))
            );
            assert!(
                matches!(&section.blocks[1], Block::Text(text) if text.kind == TextBlockKind::Paragraph)
            );
        }
    }

    #[test]
    fn left_inset_quote_rule_stops_at_structural_boundaries() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        for body in [
            "<p style='text-indent:2em'>Only first-line indentation.</p><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text.</p><img src='figure.png'/><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text.</p><p><img src='figure.png'/></p><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text<img src='figure.png' style='display:block'/></p><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text.</p><h2>Next section</h2><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text.</p><p>Ordinary prose.</p><p style='text-align:right'>Author</p>",
            "<p style='padding-left:1em'>Text.</p><p style='text-align:right;padding-left:3em'>More indented.</p>",
            "<div><p style='padding-left:1em'>Text.</p></div><div><p style='text-align:right'>Author</p></div>",
        ] {
            let section = parse_section(
                &format!("<html><body>{body}</body></html>"),
                &descriptor,
                |_| None,
            )
            .unwrap();
            assert!(
                !section
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::Quote(_))),
                "{body}"
            );
        }
    }

    #[test]
    fn recognizes_structural_quote_without_using_class_or_id_names() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .arbitrary-wrapper { margin: 1em 0; padding: 5px; background-color: #e7e7e8; }
            .arbitrary-body { margin: 1em 2em; font-style: italic; }
            .arbitrary-tail { margin: 0 2em 2em 0; text-align: right; }
        </style></head><body>
            <div class="arbitrary-wrapper">
                <p class="arbitrary-body">Quoted prose with a <a href="#note"><sup>50</sup></a> note.</p>
                <p class="arbitrary-tail">Diane Mizrachi and Alicia Salaz</p>
            </div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected one semantic quote block");
        };
        assert_eq!(quote.body.len(), 1);
        assert_eq!(quote.body[0].kind, TextBlockKind::Blockquote);
        assert_eq!(
            quote.attribution.as_ref().map(|block| block.kind),
            Some(TextBlockKind::QuoteAttribution)
        );
        assert!(quote.source.is_some());
    }

    #[test]
    fn groups_sibling_verse_lines_with_a_trailing_attribution() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .verse-line {
                font-style: italic;
                line-height: 130%;
                text-align: justify;
                text-indent: 2em;
                margin: 4pt 2em;
            }
            .verse-source {
                font-size: 0.83333em;
                line-height: 130%;
                text-align: right;
                text-indent: 2em;
                margin: 0.8em 0 5pt;
            }
        </style></head><body><div>
            <p>Ordinary prose before the verse.</p>
            <br/>
            <p class="verse-line">乃生男子，</p>
            <p class="verse-line">载寝之床，</p>
            <p class="verse-line">载衣之裳。</p>
            <br/>
            <p class="verse-line">乃生女子，</p>
            <p class="verse-line">载寝之地，</p>
            <p class="verse-line">载衣之裼。</p>
            <p class="verse-source">（《诗经》第189首）</p>
            <br/>
            <p>Ordinary prose after the verse.</p>
        </div></body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let quote = section
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::Quote(quote) => Some(quote),
                _ => None,
            })
            .expect("the sibling verse lines should form one quote");
        assert_eq!(quote.body.len(), 6);
        assert!(
            quote
                .body
                .iter()
                .all(|block| block.kind == TextBlockKind::Blockquote)
        );
        assert!(quote.body[2].style.hard_break_after);
        assert!(!quote.body[1].style.hard_break_after);
        assert!(!quote.body[3].style.hard_break_after);
        assert_eq!(
            section
                .blocks
                .iter()
                .filter(|block| matches!(block, Block::LineBreak))
                .count(),
            2
        );
        assert!(
            !section
                .blocks
                .iter()
                .any(|block| matches!(block, Block::PageBreak))
        );
        let attribution = quote
            .attribution
            .as_ref()
            .expect("the right-aligned source should remain attached");
        assert_eq!(attribution.kind, TextBlockKind::QuoteAttribution);
        assert!(attribution.content.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text.contains("《诗经》第189首")
        )));
        assert_eq!(
            section
                .blocks
                .iter()
                .filter(|block| matches!(block, Block::Quote(_)))
                .count(),
            1
        );
    }

    #[test]
    fn groups_zero_margin_epigraph_body_with_its_marked_source() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .body-line {
                font-family: serif;
                font-size: 90%;
                text-align: justify;
                text-indent: 1.5em;
                margin: 0 1.5em;
            }
            .source-line {
                font-family: serif;
                font-size: 95%;
                text-align: right;
                text-indent: 0;
                margin: 0.5em 1.5em 2em;
            }
        </style></head><body>
            <p class="body-line">We read to dream and aspire, but also to acquire.</p>
            <p class="source-line"><i>—Carol Smith, publisher and chief revenue officer at</i> Harper’s Bazaar</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected the epigraph and source to form one quote");
        };
        assert_eq!(quote.body.len(), 1);
        assert_eq!(quote.body[0].kind, TextBlockKind::Blockquote);
        let attribution = quote
            .attribution
            .as_ref()
            .expect("the marked source should remain attached");
        assert_eq!(attribution.kind, TextBlockKind::QuoteAttribution);
        assert!(attribution.content.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text.starts_with("—Carol Smith") && run.style.italic
        )));
        assert!(quote.source.is_some());
    }

    #[test]
    fn layout_only_quote_rule_accepts_an_unmarked_right_aligned_tail() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .inset { text-align: justify; margin: 0 1.5em; }
            .tail { text-align: right; margin: 0.5em 1.5em 2em; }
        </style></head><body>
            <p class="inset">Ordinary inset prose.</p>
            <p class="tail">Continue reading</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected layout-only grouping");
        };
        assert_eq!(quote.body.len(), 1);
        assert!(quote.attribution.is_some());
    }

    #[test]
    fn recognizes_attributed_unattributed_and_mixed_style_quotes_by_structure() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .verse-body { font-family: KaiTi, serif; margin: 4pt 2em; text-indent: 2em; }
            .center-line { font-family: KaiTi, serif; margin: 4pt 2em; text-align: center; font-weight: bold; }
            .credit { margin: 0.8em 0 5pt; text-align: right; font-size: 0.83em; }
            .isolated { font-family: KaiTi, serif; margin: 4pt 2em; text-indent: 4em; }
        </style></head><body><div>
            <p class="verse-body">A single quoted paragraph.</p>
            <p class="credit">The source</p>
            <p>Ordinary prose between quotations.</p>
            <p class="verse-body">First verse line.</p>
            <p class="center-line">Centered refrain.</p>
            <br/>
            <p class="verse-body">Last verse line.</p>
            <p>Ordinary prose after the verse.</p>
            <p class="isolated">An isolated quotation without a source.</p>
            <p>Final ordinary prose.</p>
        </div></body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let quotes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Quote(quote) => Some(quote),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(quotes.len(), 3);
        assert_eq!(quotes[0].body.len(), 1);
        assert!(quotes[0].attribution.is_some());
        assert_eq!(quotes[1].body.len(), 3);
        assert!(quotes[1].attribution.is_none());
        assert!(quotes[1].body[1].style.hard_break_after);
        assert_eq!(quotes[2].body.len(), 1);
        assert!(quotes[2].attribution.is_none());
    }

    #[test]
    fn repeated_inset_prose_without_quote_typography_remains_prose() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .indented { margin: 1em 2em; }
        </style></head><body>
            <p class="indented">First ordinary inset paragraph.</p>
            <p class="indented">Second ordinary inset paragraph.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert_eq!(section.blocks.len(), 2);
        assert!(section.blocks.iter().all(|block| matches!(
            block,
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                ..
            })
        )));
    }

    #[test]
    fn long_unattributed_quote_is_not_split_by_an_internal_block_limit() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let paragraphs = (1..=80)
            .map(|index| format!(r#"<p class="source-text">Quoted block {index}</p>"#))
            .collect::<String>();
        let xml = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
                .source-text {{ font-family: KaiTi, serif; margin: 4pt 2em; text-indent: 2em; }}
            </style></head><body><div>{paragraphs}<p>Ordinary prose.</p></div></body></html>"#
        );

        let section = parse_section(&xml, &descriptor, |_| unreachable!()).unwrap();
        let quotes = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Quote(quote) => Some(quote),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].body.len(), 80);
    }

    #[test]
    fn recognizes_a_standalone_paragraph_with_explicit_pullquote_semantics() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .prosequote { margin: 1em 2em; text-indent: 0; }
        </style></head><body>
            <p class="prosequote" role="doc-pullquote">A standalone quotation without an attribution.</p>
            <p>Ordinary prose after the quotation.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote), Block::Text(paragraph)] = section.blocks.as_slice() else {
            panic!("expected one quote followed by ordinary prose");
        };
        assert_eq!(quote.body.len(), 1);
        assert_eq!(quote.body[0].kind, TextBlockKind::Blockquote);
        assert!(quote.attribution.is_none());
        assert_eq!(paragraph.kind, TextBlockKind::Paragraph);
    }

    #[test]
    fn structural_quote_keeps_source_when_body_class_contains_quote() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .box { margin: 1em 0; padding: 5px; background: #eee; }
            .prosequote1 { margin: 1em 2em; text-indent: 0; font-style: italic; }
            .source { margin: 0 2em 1em 0; text-align: right; }
        </style></head><body>
            <div class="box">
                <p class="prosequote1">Quoted prose.</p>
                <p class="source">Quotation source</p>
            </div>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected one quote with an attribution");
        };
        assert_eq!(quote.body.len(), 1);
        assert_eq!(quote.body[0].kind, TextBlockKind::Blockquote);
        let attribution = quote
            .attribution
            .as_ref()
            .expect("quote source should be preserved");
        assert_eq!(attribution.kind, TextBlockKind::QuoteAttribution);
        assert!(attribution.content.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text.contains("Quotation source")
        )));
    }

    #[test]
    fn structural_quote_accepts_inline_markup_inside_the_attribution() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r##"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            div.box { margin: 1em 0; padding: 5px; background-color: #e7e7e8; }
            .prosequote1 { margin: 1em 2em; text-indent: 0; font-style: italic; }
            .source { margin: 0 2em 2em 0; text-align: right; }
        </style></head><body>
            <div class="box">
                <p class="prosequote1">“Will letter writing become a proceeding of the past?”</p>
                <p class="source"><em>Scientific American</em> 1877<a href="#note"><sup>8</sup></a></p>
            </div>
        </body></html>"##;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected inline attribution markup to remain in the structural quote");
        };
        let attribution = quote
            .attribution
            .as_ref()
            .expect("quote attribution should be recognized");
        assert_eq!(attribution.kind, TextBlockKind::QuoteAttribution);
        assert!(attribution.content.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text == "Scientific American" && run.style.italic
        )));
        assert!(attribution.content.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text == "8" && run.style.baseline == TextBaseline::Superscript
        )));
    }

    #[test]
    fn quote_semantic_word_without_quote_layout_remains_a_paragraph() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .quote-status { margin: 1em 0; text-indent: 0; }
            .quote-aside { margin: 1em 0 1em 2em; text-indent: 0; }
        </style></head><body>
            <p class="quote-status">A status message about quotations.</p>
            <p class="quote-aside">An asymmetrically indented aside.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert_eq!(section.blocks.len(), 2);
        assert!(section.blocks.iter().all(|block| matches!(
            block,
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                ..
            })
        )));
    }

    #[test]
    fn visually_bounded_text_card_without_quote_role_difference_is_not_a_quote() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .card { padding: 5px; background: #eee; }
            .tail { text-align: right; }
        </style></head><body>
            <div class="card"><p>Ordinary card content.</p><p class="tail">Continue reading</p></div>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert_eq!(section.blocks.len(), 2);
        assert!(
            section
                .blocks
                .iter()
                .all(|block| matches!(block, Block::Text(_)))
        );
    }

    #[test]
    fn semantic_blockquote_keeps_direct_cite_as_attribution() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <blockquote><p>Quoted prose.</p><cite>The source</cite></blockquote>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected one semantic quote");
        };
        assert_eq!(quote.body.len(), 1);
        assert_close(quote.body[0].style.margin_start, 24.0);
        assert_close(quote.body[0].style.indent, 0.0);
        assert_eq!(
            quote.attribution.as_ref().map(|block| block.kind),
            Some(TextBlockKind::QuoteAttribution)
        );
        let attribution = quote.attribution.as_ref().unwrap();
        let citation = attribution.content.iter().find_map(|inline| match inline {
            Inline::Text(run) if run.text.contains("The source") => Some(run),
            _ => None,
        });
        assert!(citation.is_some_and(|run| run.style.citation && run.style.italic));
    }

    #[test]
    fn inline_cite_keeps_citation_semantics_separate_from_ordinary_emphasis() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Fred Woodward designed <cite>Rolling Stone</cite>, <em>other work</em>, and <i>technical terms</i>.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Text(block)] = section.blocks.as_slice() else {
            panic!("expected one text block");
        };
        let citation = block.content.iter().find_map(|inline| match inline {
            Inline::Text(run) if run.text == "Rolling Stone" => Some(run),
            _ => None,
        });
        let emphasis = block.content.iter().find_map(|inline| match inline {
            Inline::Text(run) if run.text == "other work" => Some(run),
            _ => None,
        });
        let alternate_voice = block.content.iter().find_map(|inline| match inline {
            Inline::Text(run) if run.text == "technical terms" => Some(run),
            _ => None,
        });

        assert!(citation.is_some_and(|run| run.style.citation && run.style.italic));
        assert!(emphasis.is_some_and(|run| {
            run.style.emphasis
                && !run.style.alternate_voice
                && !run.style.citation
                && run.style.italic
        }));
        assert!(alternate_voice.is_some_and(|run| {
            run.style.alternate_voice
                && !run.style.emphasis
                && !run.style.citation
                && run.style.italic
        }));
    }

    #[test]
    fn nested_blockquote_keeps_authored_margin_without_adding_first_line_indent() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><style>
            .outer { margin-left: 2em; }
            .body { margin-left: 2em; text-indent: 2em; }
        </style></head><body>
            <blockquote class="outer"><blockquote class="body">Quoted prose.</blockquote></blockquote>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected one nested semantic quote");
        };
        assert_eq!(quote.body.len(), 1);
        assert_close(quote.body[0].style.margin_start, 64.0);
        assert_close(quote.body[0].style.indent, 32.0);
    }

    #[test]
    fn body_unicode_spacing_paragraphs_become_semantic_separators() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p>Before.</p>
            <p class="ideographic">&#x3000;</p>
            <p class="nbsp">&#160;</p>
            <p class="break"><br/></p>
            <p>After.</p>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        assert_eq!(section.blocks.len(), 5);
        assert!(matches!(section.blocks[0], Block::Text(_)));
        for block in &section.blocks[1..4] {
            let Block::Separator(separator) = block else {
                panic!("expected semantic spacing separator");
            };
            assert_eq!(separator.kind, rebook_publication::SeparatorKind::Spacing);
            assert!(!separator.in_quote);
        }
        assert!(matches!(section.blocks[4], Block::Text(_)));
    }

    #[test]
    fn body_separator_recognition_does_not_rewrite_quote_contents() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <blockquote>
                <p>First quoted paragraph.</p>
                <p>&#x3000;</p>
                <hr/>
                <p>Second quoted paragraph.</p>
            </blockquote>
        </body></html>"#;

        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let [Block::Quote(quote)] = section.blocks.as_slice() else {
            panic!("expected one quote without promoted separators");
        };
        assert_eq!(quote.body.len(), 2);
    }

    #[test]
    fn symbol_separators_preserve_their_source_text_and_require_safe_context() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html><body>
          <p id="stars" style="text-align:center">* <span>*</span>&#160;*</p>
          <p><span style="display:block;text-align:center">※※※</span></p>
          <div>• &#x200b;• •</div>
          <p>A sufficiently long ordinary paragraph before the section break.</p>
          <p style="text-align:center;margin:1em 0">————</p>
          <p>A sufficiently long ordinary paragraph following the section break.</p>
          <p style="text-align:center;margin:2em 0">▲</p>
          <p>Another sufficiently long paragraph describing the next scene.</p>
          <p>*</p><p>……</p><p>“……”</p><p>!!!</p><p>—</p>
          <p style="text-align:center">.<br/>.<br/>.</p>
          <blockquote><p>* * *</p></blockquote>
          <ul><li><p>* * *</p></li></ul>
          <p><a href='#note'>***</a></p>
        </body></html>"#;
        let section = parse_section(xml, &descriptor, |_| unreachable!()).unwrap();
        let separators = section
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Separator(s) if s.kind == rebook_publication::SeparatorKind::Symbols => {
                    Some(s)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(separators.len(), 5);
        let original = separators[0].text.as_ref().unwrap();
        assert_eq!(original.style.align, TextAlignment::Center);
        assert!(original.source.is_some());
        assert!(
            section
                .anchors
                .iter()
                .any(|a| a.fragment == "stars"
                    && a.source == original.source.as_ref().unwrap().start)
        );
        assert!(section.blocks.iter().any(
            |b| matches!(b,Block::Quote(q) if q.body.iter().any(|p| text_block_text(p)=="* * *"))
        ));
        for expected in ["*", "……", "“……”", "!!!", "—"] {
            assert!(
                section
                    .blocks
                    .iter()
                    .any(|b| matches!(b,Block::Text(t) if text_block_text(t)==expected)),
                "lost {expected}"
            );
        }
    }

    #[test]
    fn image_classifier_only_promotes_uncaptioned_body_images() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("OPS/chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
            <p><img src="rule.png" alt="image"/></p>
            <figure><img src="rule.png" alt="image"/><figcaption>A real figure.</figcaption></figure>
        </body></html>"#;

        let section = parse_section_with_image_classifier(
            xml,
            &descriptor,
            |_| unreachable!(),
            |href| href.path().ends_with("rule.png"),
        )
        .unwrap();
        let [Block::Separator(separator), Block::Figure(_)] = section.blocks.as_slice() else {
            panic!("expected one ornament separator followed by one figure");
        };
        assert_eq!(separator.kind, rebook_publication::SeparatorKind::Ornament);
        assert_eq!(
            separator.image.as_ref().map(|image| image.href.path()),
            Some("OPS/rule.png")
        );
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
}
