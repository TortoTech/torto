use std::collections::HashMap;
use std::sync::Arc;

use rebook_publication::{
    Block, Book, BookSource, FixedDocument, ImageBlock, ImageStyle, Inline, Metadata, PublicationError,
    PublicationId, PublicationUrl, RenditionLayout, Resource, Section, SpineItem, SpineItemId,
    TableOfContentsOrigin, TextBlock, TextBlockKind, TocEntry, heading_ordinal_key,
    promote_single_toc_root,
};

use crate::{BookFormat, FormatError, conversion_error};

pub(crate) struct SourceBook {
    pub id: String,
    pub metadata: Metadata,
    pub sections: Vec<SourceSection>,
    pub table_of_contents: Vec<SourceTocEntry>,
    pub resources: Vec<SourceResource>,
    pub cover_path: Option<String>,
}

pub(crate) struct SourceSection {
    pub title: String,
    pub content: SectionContent,
    pub linear: bool,
    pub properties: Vec<String>,
}

pub(crate) enum SectionContent {
    Html(String),
    Image { resource_path: String, alt: String },
}

pub(crate) struct SourceResource {
    pub path: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub(crate) struct SourceTocEntry {
    pub label: String,
    pub href: String,
    pub children: Vec<SourceTocEntry>,
}

// Only KF8 persists this descriptor. Chapter bodies and runtime caches are
// recreated from the pinned source and are never serialized.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct DirectBookSource {
    #[serde(skip)]
    kindle: Option<Box<crate::kf8::indexed::Backend>>,
    #[serde(skip)]
    is_markdown: bool,
    #[serde(skip)]
    pub(super) markdown_archive: Option<Box<crate::markdown::Archive>>,
    book: Book,
    canvas_options: Option<crate::fixed::CanvasOptions>,
    table_of_contents_origin: TableOfContentsOrigin,
    #[serde(skip)]
    sections: Vec<SectionContent>,
    resources: HashMap<String, StoredResource>,
    #[serde(skip)]
    toc_heading_hints: HashMap<String, Vec<TocHeadingHint>>,
    #[serde(skip)]
    html_context: crate::HtmlContext,
    cover_page: Option<PublicationUrl>,
    fragment_sections: HashMap<String, Option<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TocHeadingHint {
    pub(crate) label: String,
    pub(crate) fragment: Option<String>,
    pub(crate) level: u8,
}

const PATH_ONLY_HEADING_SEARCH_BLOCKS: usize = 8;

pub(crate) fn collect_toc_heading_hints(
    entries: &[TocEntry],
) -> HashMap<String, Vec<TocHeadingHint>> {
    fn visit(entries: &[TocEntry], depth: u8, hints: &mut HashMap<String, Vec<TocHeadingHint>>) {
        for entry in entries {
            if let Some(href) = &entry.href {
                let label = normalize_heading_text(&entry.label);
                if !label.is_empty() {
                    hints
                        .entry(href.path().to_owned())
                        .or_default()
                        .push(TocHeadingHint {
                            label,
                            fragment: href.fragment().map(str::to_owned),
                            level: depth.clamp(1, 6),
                        });
                }
            }
            visit(&entry.children, depth.saturating_add(1), hints);
        }
    }

    let mut hints = HashMap::new();
    visit(entries, 1, &mut hints);
    hints
}

pub(crate) fn promote_toc_headings(section: &mut Section, hints: &[TocHeadingHint]) {
    // Two adjacent destinations such as "Chapter 1" and "1.1 Design"
    // must never be joined into one split title. Index once per document.
    let nodes: HashMap<_, _> = section
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(i, block)| {
            let Block::Text(t) = block else { return None };
            Some((&t.source.as_ref()?.start.node, i))
        })
        .collect();
    let anchors: HashMap<_, _> = section
        .anchors
        .iter()
        .filter_map(|a| Some((a.fragment.as_str(), *nodes.get(&a.source.node)?)))
        .collect();
    let target = |hint: &TocHeadingHint| anchors.get(hint.fragment.as_deref()?).copied();
    let destinations: std::collections::HashSet<_> = hints.iter().filter_map(target).collect();
    for hint in hints {
        let anchored_index = target(hint);
        let search_range = heading_search_range(section.blocks.len(), anchored_index);
        let mut matches = search_range
            .clone()
            .filter_map(|index| heading_candidate(&section.blocks, index, hint))
            .filter(|candidate| match candidate {
                HeadingCandidate::Split { ordinal, title } => [ordinal, title]
                    .into_iter()
                    .all(|i| Some(*i) == anchored_index || !destinations.contains(i)),
                HeadingCandidate::Single(_) => true,
            })
            .collect::<Vec<_>>();
        // A title-only TOC label can identify the second half of a split
        // heading. Prefer its validated pair over that same title on its own.
        let paired_titles = matches
            .iter()
            .filter_map(|candidate| match candidate {
                HeadingCandidate::Split { title, .. } => Some(*title),
                HeadingCandidate::Single(_) => None,
            })
            .collect::<Vec<_>>();
        matches.retain(|candidate| !matches!(candidate, HeadingCandidate::Single(index) if paired_titles.contains(index)));
        let [candidate] = matches.as_slice() else {
            continue;
        };
        match *candidate {
            HeadingCandidate::Single(index) => {
                if let Some(Block::Text(text)) = section.blocks.get_mut(index)
                    && text.kind == TextBlockKind::Paragraph
                {
                    text.set_unified_heading(TextBlockKind::Heading(hint.level));
                }
            }
            HeadingCandidate::Split { ordinal, title } => {
                let Ok([Block::Text(ordinal), Block::Text(title)]) =
                    section.blocks.get_disjoint_mut([ordinal, title])
                else {
                    continue;
                };
                ordinal.set_unified_heading(TextBlockKind::HeadingOrdinal(hint.level));
                title.set_unified_heading(TextBlockKind::Heading(hint.level));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeadingCandidate {
    Single(usize),
    Split { ordinal: usize, title: usize },
}

fn heading_search_range(
    block_count: usize,
    anchored_index: Option<usize>,
) -> std::ops::Range<usize> {
    if let Some(index) = anchored_index {
        index.saturating_sub(1)..index.saturating_add(2).min(block_count)
    } else {
        0..PATH_ONLY_HEADING_SEARCH_BLOCKS.min(block_count)
    }
}

fn heading_candidate(
    blocks: &[Block],
    index: usize,
    hint: &TocHeadingHint,
) -> Option<HeadingCandidate> {
    let block = heading_text_block(blocks.get(index)?)?;
    if heading_labels_match(&normalized_text_block(block), &hint.label) {
        return Some(HeadingCandidate::Single(index));
    }

    let title_index = (index.checked_add(1)?..blocks.len().min(index + 5))
        .find(|&i| !rebook_publication::is_heading_separator(&blocks[i]))?;
    let title = heading_text_block(blocks.get(title_index)?)?;
    let ordinal = normalized_text_block(block);
    let title_text = normalized_text_block(title);
    (heading_ordinal_key(&ordinal).is_some()
        && title_text.chars().any(char::is_alphabetic)
        && (split_heading_matches(&ordinal, &title_text, &hint.label)
            || block.kind.is_heading()
                && title.kind.is_heading()
                && heading_labels_match(&title_text, &hint.label)))
    .then_some(HeadingCandidate::Split {
        ordinal: index,
        title: title_index,
    })
}

fn heading_text_block(block: &Block) -> Option<&TextBlock> {
    match block {
        Block::Text(text)
            if matches!(
                text.kind,
                TextBlockKind::Paragraph
                    | TextBlockKind::Heading(_)
                    | TextBlockKind::HeadingOrdinal(_)
            ) =>
        {
            Some(text)
        }
        _ => None,
    }
}

fn split_heading_matches(ordinal: &str, title: &str, hint: &str) -> bool {
    if title.is_empty() {
        return false;
    }
    let Some(ordinal_key) = heading_ordinal_key(ordinal) else {
        return false;
    };
    let Some((hint_ordinal, hint_title)) = split_heading_label(hint) else {
        return false;
    };
    ordinal_key == hint_ordinal && heading_labels_match(title, hint_title)
}

fn heading_labels_match(left: &str, right: &str) -> bool {
    heading_match_key(left) == heading_match_key(right)
}

fn heading_match_key(text: &str) -> String {
    text.chars()
        .filter(|character| {
            !character.is_whitespace()
                && !matches!(
                    character,
                    ':' | '.'
                        | '-'
                        | '\u{2010}'
                        | '\u{2011}'
                        | '\u{2012}'
                        | '\u{2013}'
                        | '\u{2014}'
                )
        })
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn split_heading_label(label: &str) -> Option<(String, &str)> {
    let trimmed = label.trim();
    // Prefer the longest valid prefix: dotted ordinals and number words can
    // contain punctuation/spaces themselves. Require a textual title after it.
    trimmed
        .char_indices()
        .skip(1)
        .take(96)
        .filter_map(|(index, _)| {
            let ordinal = heading_ordinal_key(&trimmed[..index])?;
            let title = trimmed[index..].trim_start_matches(|ch: char| {
                ch.is_whitespace() || matches!(ch, ':' | '.' | '-' | '–' | '—')
            });
            (!title.is_empty() && title.chars().any(char::is_alphabetic))
                .then_some((ordinal, title))
        })
        .last()
}

fn normalized_text_block(block: &TextBlock) -> String {
    let mut text = String::new();
    for inline in &block.content {
        match inline {
            Inline::Ruby(run) => run.base.iter().for_each(|r| text.push_str(&r.text)),
            Inline::Text(run) => text.push_str(&run.text),
            Inline::Math(run) => text.push_str(run.source.copy_text()),
            Inline::Image(_) => {}
            Inline::Break => text.push(' '),
        }
    }
    normalize_heading_text(&text)
}

fn normalize_heading_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredResource {
    href: PublicationUrl,
    media_type: String,
    bytes: Arc<[u8]>,
}

/// Preserve structural roots. Only a redundant book/contents wrapper may
/// be hidden, and its children must not be reinterpreted as a flat index.
pub(crate) fn publication_toc(entries: Vec<TocEntry>, title: &str) -> Vec<TocEntry> {
    if let [row] = &entries[..]
        && !row.children.is_empty()
    {
        let label = normalize_heading_text(&row.label);
        if label == normalize_heading_text(title)
            || matches!(
                label.as_str(),
                "目录" | "目 录" | "目錄" | "contents" | "table of contents"
            )
        {
            return promote_single_toc_root(entries);
        }
    }
    rebook_publication::resolve_toc(entries)
}

impl DirectBookSource {
    pub(crate) fn open(book: SourceBook, format: BookFormat) -> Result<Self, FormatError> {
        Self::open_with_targets(book, format, None, None)
    }

    pub(crate) fn open_with_targets(
        mut book: SourceBook,
        format: BookFormat,
        targets: Option<&std::collections::HashSet<String>>,
        canvas_options: Option<crate::fixed::CanvasOptions>,
    ) -> Result<Self, FormatError> {
        let mut descriptors = Vec::with_capacity(book.sections.len());
        let mut sections = Vec::with_capacity(book.sections.len());
        let mut fallback_toc = Vec::new();
        for (index, section) in book.sections.into_iter().enumerate() {
            let number = index + 1;
            let id = SpineItemId::new(format!("section-{number}"))?;
            let href = PublicationUrl::parse(&format!("Text/section-{number}.xhtml"))?;
            if section.linear {
                fallback_toc.push(TocEntry {
                    label: section.title.clone(),
                    href: Some(href.clone()),
                    children: Vec::new(),
                });
            }
            descriptors.push(SpineItem {
                id,
                href,
                media_type: "application/xhtml+xml".into(),
                linear: section.linear,
                properties: section.properties,
            });
            sections.push(section.content);
        }
        if descriptors.is_empty() {
            return Err(conversion_error(format, "没有可阅读的正文"));
        }

        if let Some(options) = canvas_options {
            book.metadata.layout = RenditionLayout::PrePaginated;
            crate::fixed::annotate(&mut descriptors, options.rtl, |_, _| {
                Some(crate::fixed::Placement::Auto)
            });
        }

        let table_of_contents_origin = if book.table_of_contents.is_empty() {
            TableOfContentsOrigin::Fallback
        } else {
            TableOfContentsOrigin::Embedded
        };
        let table_of_contents = if table_of_contents_origin == TableOfContentsOrigin::Fallback {
            fallback_toc
        } else {
            book.table_of_contents
                .into_iter()
                .map(parse_toc_entry)
                .collect::<Result<Vec<_>, _>>()?
        };
        // Synthetic page/chunk labels (notably MOBI6 "Chapter N") are not
        // authored chapter boundaries and cannot enclose an unnumbered row.
        let synthetic = table_of_contents_origin == TableOfContentsOrigin::Fallback
            && table_of_contents.iter().enumerate().any(|(i, row)| {
                row.label == format!("Chapter {}", i + 1) || row.label == format!("Page {}", i + 1)
            });
        let table_of_contents = if synthetic {
            table_of_contents
        } else if format == BookFormat::Pdf
            && table_of_contents.iter().all(|r| r.children.is_empty())
        {
            crate::pdf_reflow::resolve_outline(table_of_contents, &mut descriptors)
        } else {
            publication_toc(table_of_contents, &book.metadata.title)
        };
        let toc_heading_hints = if book.metadata.layout == RenditionLayout::Reflowable {
            collect_toc_heading_hints(&table_of_contents)
        } else {
            HashMap::new()
        };
        let mut navigation_documents = Vec::new();
        let mut cover_page = None;
        let mut fragment_sections = HashMap::new();
        for (index, content) in sections.iter().enumerate() {
            let SectionContent::Html(content) = content else {
                continue;
            };
            if targets.is_none_or(|targets| !targets.is_empty()) {
                collect_fragment_sections(content, index, &mut fragment_sections, targets);
            }
            // Parse only metadata candidates; normal chapters remain lazy.
            if content.contains("<nav")
                || content.contains("<guide")
                || content.contains("doc-cover")
                || content.contains("\"cover\"")
                || content.contains("'cover'")
            {
                if let Ok(xml) = html_document(content) {
                    navigation_documents.extend(crate::html_context::navigation_documents(
                        &xml,
                        &descriptors[index].href,
                    ));
                    if cover_page.is_none() {
                        cover_page =
                            crate::html_context::cover_page(&xml, &descriptors[index].href);
                    }
                }
            }
        }
        let html_context = crate::HtmlContext::new(&table_of_contents, navigation_documents);
        if book.metadata.layout == RenditionLayout::Reflowable {
            html_context.mark_note_sections(&mut descriptors);
            crate::continuations::mark_quote_continuations(
                &mut descriptors,
                &table_of_contents,
                |href| {
                    let index = descriptors_index(href, sections.len())?;
                    let SectionContent::Html(content) = &sections[index] else {
                        return None;
                    };
                    html_document(content).ok()
                },
            );
        }
        let cover = book
            .cover_path
            .as_deref()
            .map(PublicationUrl::parse)
            .transpose()?;
        let resources = book
            .resources
            .into_iter()
            .map(|resource| {
                let href = PublicationUrl::parse(&resource.path)?;
                Ok((
                    href.path().to_owned(),
                    StoredResource {
                        href,
                        media_type: resource.media_type,
                        bytes: resource.bytes.into(),
                    },
                ))
            })
            .collect::<Result<HashMap<_, _>, PublicationError>>()?;
        Ok(Self {
            kindle: None,
            canvas_options,
            is_markdown: format.is_markdown(),
            markdown_archive: None,
            book: Book {
                id: PublicationId::new(book.id)?,
                metadata: book.metadata,
                cover,
                sections: descriptors,
                table_of_contents,
            },
            table_of_contents_origin,
            sections,
            resources,
            toc_heading_hints,
            html_context,
            cover_page,
            fragment_sections,
        })
    }
}

impl DirectBookSource {
    fn is_svg(&self, href: &PublicationUrl) -> bool {
        self.resources.get(href.path()).is_some_and(|r| r.media_type == "image/svg+xml")
            || self.markdown_archive.as_ref().is_some_and(|zip| zip.is_svg(href))
    }

    pub(crate) fn is_indexed_kindle(&self) -> bool {
        self.kindle.is_some()
    }

    pub(crate) fn navigation(&self) -> &[PublicationUrl] {
        &self.html_context.navigation_documents
    }

    pub(crate) fn bind_kindle(&mut self, backend: crate::kf8::indexed::Backend, navigation: Option<Vec<PublicationUrl>>) {
        self.sections = Vec::new();
        self.kindle = Some(Box::new(backend));
        if let Some(navigation) = navigation {
            self.html_context = crate::HtmlContext::new(&self.book.table_of_contents, navigation);
            if self.book.metadata.layout == RenditionLayout::Reflowable {
                self.toc_heading_hints = collect_toc_heading_hints(&self.book.table_of_contents);
            }
        }
    }

    fn parse_section_ir(
        &self,
        index: usize,
        ignore_body_margins: bool,
        canvas: Option<&mut Option<FixedDocument>>,
    ) -> Result<Section, PublicationError> {
        let descriptor = self
            .book
            .sections
            .get(index)
            .ok_or_else(|| PublicationError::ResourceNotFound(format!("section {index}")))?;
        let chapter;
        let content = if let Some(kindle) = &self.kindle {
            chapter = SectionContent::Html(kindle.section(index)?);
            &chapter
        } else {
            self.sections.get(index)
                .ok_or_else(|| PublicationError::ResourceNotFound(format!("section {index}")))?
        };
        match content {
            SectionContent::Html(body) => {
                let document = html_document(body).map_err(PublicationError::InvalidPublication)?;
                let document = resolve_fragment_links(document, index, &self.fragment_sections)
                    .map_err(PublicationError::InvalidPublication)?;
                let mut section = rebook_html::parse_section_with_canvas(
                    &document,
                    descriptor,
                    |href| {
                        self.resources
                            .get(href.path())
                            .map(|resource| String::from_utf8_lossy(&resource.bytes).into_owned())
                    },
                    |href| self.html_context.is_separator_size(href, || {
                        self.image_resource_dimensions(href).ok().flatten()
                    }),
                    |href| self.image_resource_dimensions(href).ok().flatten(),
                    |href| {
                        self.html_context.font_traits(href, || self.resources.get(href.path()).map(|r| &r.bytes))
                    },
                    rebook_html::SectionParseHints { ignore_body_margins, ..self.html_context.hints(descriptor) },
                    canvas,
                )
                .map_err(|error| PublicationError::InvalidPublication(error.to_string()))?;
                if self.is_markdown {
                    // Fenced and indented Markdown already declare literal code.
                    // Preserve whitespace and keep AI from reclassifying it.
                    for text in section.blocks.iter_mut().flat_map(Block::text_blocks_mut) {
                        if text.kind == TextBlockKind::Preformatted {
                            text.style.code_role = Some(rebook_publication::CodeRole::Confirmed);
                            text.style.literal_links = true;
                        }
                    }
                }
                if !descriptor.is_fixed_canvas()
                    && let Some(hints) = self.toc_heading_hints.get(descriptor.href.path())
                {
                    promote_toc_headings(&mut section, hints);
                }
                Ok(section)
            }
            SectionContent::Image { resource_path, alt } => {
                let href = PublicationUrl::parse(resource_path)?;
                Ok(Section {
                    id: descriptor.id.clone(),
                    href: descriptor.href.clone(),
                    blocks: vec![Block::Image(ImageBlock {
                        decoration: None,
                        ocr_text: None,
                        formula_image: false,
                        formula: None,
                        href,
                        alt: alt.clone(),
                        style: ImageStyle::default(),
                        source: None,
                        text_layer: None,
                    })],
                    anchors: Vec::new(),
                })
            }
        }
    }
}

impl BookSource for DirectBookSource {
    fn image_resource_dimensions(
        &self,
        href: &PublicationUrl,
    ) -> Result<Option<[u32; 2]>, PublicationError> {
        Ok(self.resources.get(href.path()).map(|r| r.bytes.as_ref())
            .and_then(crate::html_context::image_dimensions)
            .or_else(|| self.markdown_archive.as_ref()?.dimensions(href))
            .or_else(|| self.kindle.as_ref()?.dimensions(href)))
    }

    fn raster_resource(&self, href: &PublicationUrl) -> Result<Option<rebook_publication::RasterResource>, PublicationError> {
        if self.is_svg(href) { crate::svg::raster(self, href) } else { Ok(None) }
    }
    fn raster_resource_dimensions(&self, href: &PublicationUrl) -> Result<Option<[u32; 2]>, PublicationError> {
        if self.is_svg(href) { self.html_context.svg_dimensions.get(self, href) } else { Ok(None) }
    }
    fn book(&self) -> &Book {
        &self.book
    }

    fn table_of_contents_origin(&self) -> TableOfContentsOrigin {
        self.table_of_contents_origin
    }

    fn cover_section(&self) -> Result<Option<Section>, PublicationError> {
        let Some(href) = &self.cover_page else {
            return Ok(None);
        };
        let Some(index) = descriptors_index(href, self.book.sections.len()) else {
            return Ok(None);
        };
        self.parse_section(index).map(Some)
    }

    fn fixed_document(&self, index: usize) -> Result<Option<FixedDocument>, PublicationError> {
        if !self.book.sections.get(index).is_some_and(SpineItem::is_fixed_canvas) {
            return Ok(None);
        }
        if let Some(SectionContent::Image { resource_path, .. }) = self.sections.get(index) {
            return Ok(Some(FixedDocument::Image(PublicationUrl::parse(resource_path)?)));
        }
        let mut canvas = None;
        let options = self.canvas_options.unwrap_or_default();
        self.parse_section_ir(index, options.ignore_body_margins, Some(&mut canvas))?;
        if let (Some(size), Some(FixedDocument::Xhtml { viewport, .. })) =
            (options.size, &mut canvas)
        {
            // An authored page viewport overrides the publication-wide default.
            for (dimension, fallback) in viewport.iter_mut().zip(size) {
                dimension.get_or_insert_with(|| fallback.to_string());
            }
        }
        Ok(canvas)
    }

    fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
        self.parse_section_ir(index, false, None)
    }

    fn parse_section_without_body_margins(&self, index: usize,
    ) -> Result<Section, PublicationError> {
        self.parse_section_ir(index, true, None)
    }

    fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
        if let Some(resource) = self.markdown_archive.as_ref().and_then(|book| book.image(href)) {
            return resource;
        }
        if let Some(resource) = self.kindle.as_ref().and_then(|book| book.image(href)) {
            return resource;
        }
        let resource = self
            .resources
            .get(href.resource_url().path())
            .ok_or_else(|| PublicationError::ResourceNotFound(href.to_string()))?;
        Ok(Resource {
            href: resource.href.clone(),
            media_type: resource.media_type.clone(),
            bytes: Arc::clone(&resource.bytes),
        })
    }
}

pub(crate) fn html_document(content: &str) -> Result<String, String> {
    if content.to_ascii_lowercase().contains("<html") {
        crate::markup::html(content, crate::markup::Limits::default())
            .map(std::borrow::Cow::into_owned)
    } else {
        let document = format!(
            "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xmlns:mbp=\"http://mobipocket.com/ns/mbp\"><head></head><body>{content}</body></html>"
        );
        crate::markup::html_fragment(&document, crate::markup::Limits::default())
            .map(std::borrow::Cow::into_owned)
    }
}

fn descriptors_index(href: &PublicationUrl, section_count: usize) -> Option<usize> {
    let index = href
        .path()
        .strip_prefix("Text/section-")?
        .strip_suffix(".xhtml")?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    (index < section_count).then_some(index)
}

fn collect_fragment_sections(
    content: &str,
    index: usize,
    fragments: &mut HashMap<String, Option<usize>>,
    targets: Option<&std::collections::HashSet<String>>,
) {
    let mut reader = quick_xml::Reader::from_str(content);
    loop {
        match reader.read_event() {
            Ok(
                quick_xml::events::Event::Start(element) | quick_xml::events::Event::Empty(element),
            ) => {
                for attribute in element
                    .attributes()
                    .flatten()
                    .filter(|attribute| {
                        let key = attribute.key.as_ref();
                        key.eq_ignore_ascii_case(b"id") || key.eq_ignore_ascii_case(b"name")
                            || key.eq_ignore_ascii_case(b"aid")
                    })
                {
                    if let Ok(id) = attribute.decoded_and_normalized_value(
                        quick_xml::XmlVersion::Implicit1_0,
                        reader.decoder(),
                    ) {
                        if targets.is_some_and(|targets| !targets.contains(id.as_ref())) {
                            continue;
                        }
                        fragments
                            .entry(id.into_owned())
                            .and_modify(|section| {
                                if *section != Some(index) {
                                    *section = None;
                                }
                            })
                            .or_insert(Some(index));
                    }
                }
            }
            Ok(quick_xml::events::Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

fn resolve_fragment_links(
    document: String,
    index: usize,
    fragments: &HashMap<String, Option<usize>>,
) -> Result<String, String> {
    use quick_xml::events::{BytesStart, Event};
    if !document.contains('#') {
        return Ok(document);
    }
    let mut reader = quick_xml::Reader::from_str(&document);
    let mut writer = quick_xml::Writer::new(Vec::new());
    loop {
        let event = reader.read_event().map_err(|error| error.to_string())?;
        let empty = matches!(event, Event::Empty(_));
        let event = match event {
            Event::Eof => break,
            Event::Start(element) | Event::Empty(element) => {
                let target = element
                    .attributes()
                    .flatten()
                    .find(|attribute| attribute.key.as_ref() == b"href")
                    .and_then(|attribute| {
                        attribute
                            .decoded_and_normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .ok()
                            .map(|value| value.into_owned())
                    })
                    .and_then(|href| {
                        let fragment = href.strip_prefix('#')?;
                        let section = fragments.get(fragment).copied().flatten()?;
                        (section != index)
                            .then(|| format!("section-{}.xhtml#{fragment}", section + 1))
                    });
                let element = if let Some(target) = target {
                    let name = String::from_utf8_lossy(element.name().as_ref()).into_owned();
                    let mut rewritten = BytesStart::new(name);
                    for attribute in element
                        .attributes()
                        .flatten()
                        .filter(|attribute| attribute.key.as_ref() != b"href")
                    {
                        rewritten.push_attribute(attribute);
                    }
                    rewritten.push_attribute(("href", target.as_str()));
                    rewritten
                } else {
                    element
                };
                if empty {
                    Event::Empty(element)
                } else {
                    Event::Start(element)
                }
            }
            event => event,
        };
        writer
            .write_event(event)
            .map_err(|error| error.to_string())?;
    }
    String::from_utf8(writer.into_inner()).map_err(|error| error.to_string())
}

fn parse_toc_entry(entry: SourceTocEntry) -> Result<TocEntry, PublicationError> {
    Ok(TocEntry {
        label: entry.label,
        href: Some(PublicationUrl::parse(&entry.href)?),
        children: entry
            .children
            .into_iter()
            .map(parse_toc_entry)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

pub(crate) fn escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn escape_attribute(value: &str) -> String {
    escape_text(value)
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use rebook_publication::{BookSource, RenditionLayout, TextBlockKind};

    use super::*;

    fn heading_fixture(xml: &str, label: &str) -> Section {
        DirectBookSource::open(
            SourceBook {
                id: "heading-recovery-test".into(),
                metadata: Metadata::default(),
                sections: vec![SourceSection {
                    title: "Chapter".into(),
                    content: SectionContent::Html(xml.into()),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: label.into(),
                    href: "Text/section-1.xhtml#chapter".into(),
                    children: vec![],
                }],
                resources: vec![],
                cover_path: None,
            },
            BookFormat::Epub,
        )
        .unwrap()
        .parse_section(0)
        .unwrap()
    }

    #[test]
    fn split_heading_crosses_a_decorative_rule_but_never_body_text() {
        let section = heading_fixture(
            "<h1 id='chapter'>PART IV</h1><hr/><h1>PROFICIENT READERS</h1>",
            "Part IV: Proficient Readers",
        );
        assert!(
            matches!(&section.blocks[0],Block::Text(t) if t.kind==TextBlockKind::HeadingOrdinal(1))
        );
        assert!(rebook_publication::is_heading_separator(&section.blocks[1]));
        assert!(matches!(&section.blocks[2],Block::Text(t) if t.kind==TextBlockKind::Heading(1)));
        let section = heading_fixture(
            "<h1 id='chapter'>PART IV</h1><p>Intervening body text.</p><h1>PROFICIENT READERS</h1>",
            "Part IV: Proficient Readers",
        );
        assert!(
            !matches!(&section.blocks[0],Block::Text(t) if t.kind==TextBlockKind::HeadingOrdinal(1))
        );
    }

    #[test]
    fn split_heading_recovery_handles_appendices_dotted_ordinals_and_title_only_toc_labels() {
        for (xml, label) in [
            (
                "<p id='chapter'>Appendix C</p><p>CONNECTIONIST MODELS</p>",
                "Appendix C—Connectionist Models",
            ),
            (
                "<h1 id='chapter'>1</h1><h1>Thinking with Sensations</h1>",
                "Thinking with Sensations",
            ),
            ("<h2>1.1</h2><h2 id='chapter'>Models</h2>", "1.1 Models"),
            (
                "<h1 id='chapter'>第1章</h1><h1>社会工程初探</h1>",
                "第1章 社会工程初探",
            ),
        ] {
            let section = heading_fixture(xml, label);
            assert!(
                matches!(&section.blocks[0], Block::Text(t) if t.kind == TextBlockKind::HeadingOrdinal(1)),
                "{label}"
            );
            assert!(
                matches!(&section.blocks[1], Block::Text(t) if t.kind == TextBlockKind::Heading(1)),
                "{label}"
            );
            let ranges: Vec<_> = section
                .blocks
                .iter()
                .filter_map(|b| {
                    if let Block::Text(t) = b {
                        t.source.as_ref()
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(ranges.len(), 2);
            assert_ne!(ranges[0].start.node, ranges[1].start.node);
            assert_eq!(section.anchors.len(), 1);
        }
    }

    #[test]
    fn split_heading_recovery_rejects_page_numbers_formulas_and_ordinal_collisions() {
        for (xml, label) in [
            (
                "<h2 id='chapter'>CHAPTER 6</h2><h3>81</h3><p>Through the Looking Glass</p>",
                "CHAPTER 6, 81",
            ),
            (
                "<p id='chapter'>0.9206</p><h2>Gaps between Primes</h2>",
                "Gaps between Primes",
            ),
            ("<h2 id='chapter'>1.1</h2><h2>Models</h2>", "11 Models"),
            ("<h2 id='chapter'>A</h2><p>Abrahamson, Dor</p>", "A"),
        ] {
            let section = heading_fixture(xml, label);
            assert!(!section.blocks.iter().any(|b| matches!(b, Block::Text(t) if matches!(t.kind, TextBlockKind::HeadingOrdinal(_)))), "{label}");
        }
    }

    #[test]
    fn direct_source_promotes_a_single_toc_root() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "wrapped-toc-test".into(),
                metadata: Metadata {
                    title: "Sample Book".into(),
                    authors: Vec::new(),
                    languages: Vec::new(),
                    layout: RenditionLayout::PrePaginated,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Page 1".into(),
                    content: SectionContent::Html("<p>Page 1</p>".into()),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "目 录".into(),
                    href: "Text/section-1.xhtml".into(),
                    children: vec![
                        SourceTocEntry {
                            label: "Preface".into(),
                            href: "Text/section-1.xhtml#preface".into(),
                            children: Vec::new(),
                        },
                        SourceTocEntry {
                            label: "Chapter One".into(),
                            href: "Text/section-1.xhtml#chapter-one".into(),
                            children: Vec::new(),
                        },
                    ],
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Pdf,
        )
        .unwrap();

        assert_eq!(source.book().table_of_contents.len(), 2);
        assert_eq!(source.book().table_of_contents[0].label, "Preface");
        assert_eq!(source.book().table_of_contents[1].label, "Chapter One");
    }

    #[test]
    fn direct_source_parses_lazy_html_toc_fragments_and_resources() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "direct-source-test".into(),
                metadata: Metadata {
                    title: "Direct".into(),
                    authors: Vec::new(),
                    languages: Vec::new(),
                    layout: RenditionLayout::Reflowable,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Chapter".into(),
                    content: SectionContent::Html(
                        "<h1 id=\"chapter\">Chapter</h1><img src=\"../Images/cover.png\"/>".into(),
                    ),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Chapter".into(),
                    href: "Text/section-1.xhtml#chapter".into(),
                    children: Vec::new(),
                }],
                resources: vec![SourceResource {
                    path: "Images/cover.png".into(),
                    media_type: "image/png".into(),
                    bytes: vec![1, 2, 3],
                }],
                cover_path: Some("Images/cover.png".into()),
            },
            BookFormat::Fb2,
        )
        .unwrap();

        assert_eq!(
            source.book().table_of_contents[0]
                .href
                .as_ref()
                .and_then(PublicationUrl::fragment),
            Some("chapter")
        );
        let section = source.parse_section(0).unwrap();
        assert_eq!(section.anchors[0].fragment, "chapter");
        let cover = source
            .resource(source.book().cover.as_ref().unwrap())
            .unwrap();
        assert_eq!(cover.bytes.as_ref(), [1, 2, 3]);
    }

    #[test]
    fn reflowable_direct_source_promotes_an_exact_toc_paragraph() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "toc-heading-test".into(),
                metadata: Metadata {
                    title: "Direct".into(),
                    authors: Vec::new(),
                    languages: Vec::new(),
                    layout: RenditionLayout::Reflowable,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Chapter".into(),
                    content: SectionContent::Html(
                        "<p id=\"alignment\" style=\"font-size: 0.8em\">ALIGNMENT</p><p>Body.</p>"
                            .into(),
                    ),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Alignment".into(),
                    href: "Text/section-1.xhtml#alignment".into(),
                    children: Vec::new(),
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Azw3,
        )
        .unwrap();

        let section = source.parse_section(0).unwrap();
        let Some(Block::Text(heading)) = section.blocks.first() else {
            panic!("first block should be text");
        };
        assert_eq!(heading.kind, TextBlockKind::Heading(1));
        let Some(Inline::Text(run)) = heading.content.first() else {
            panic!("heading should retain authored text");
        };
        assert!((run.style.size_scale - 0.8).abs() < 0.001);
    }

    #[test]
    fn reflowable_direct_source_promotes_a_split_number_and_title() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "split-toc-heading-test".into(),
                metadata: Metadata {
                    title: "Direct".into(),
                    authors: Vec::new(),
                    languages: vec!["en".into()],
                    layout: RenditionLayout::Reflowable,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Chapter".into(),
                    content: SectionContent::Html(
                        "<p id=\"chapter-1\">1</p><p>Why Goal Setting Is Broken</p><p>Body.</p>"
                            .into(),
                    ),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Chapter 1: Why Goal Setting Is Broken".into(),
                    href: "Text/section-1.xhtml#chapter-1".into(),
                    children: Vec::new(),
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Epub,
        )
        .unwrap();

        let section = source.parse_section(0).unwrap();
        assert!(matches!(
            section.blocks.first(),
            Some(Block::Text(text)) if text.kind == TextBlockKind::HeadingOrdinal(1)
        ));
        assert!(matches!(
            section.blocks.get(1),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Heading(1)
        ));
    }

    #[test]
    fn reflowable_direct_source_groups_an_authored_part_heading() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "split-part-heading-test".into(),
                metadata: Metadata {
                    title: "Direct".into(),
                    authors: Vec::new(),
                    languages: vec!["en".into()],
                    layout: RenditionLayout::Reflowable,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Part".into(),
                    content: SectionContent::Html(
                        "<h2 id=\"part-one\">Part I</h2><h2>Introduction</h2><p>Body.</p>".into(),
                    ),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Part I Introduction".into(),
                    href: "Text/section-1.xhtml#part-one".into(),
                    children: Vec::new(),
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Epub,
        )
        .unwrap();

        let section = source.parse_section(0).unwrap();
        assert!(matches!(
            section.blocks.first(),
            Some(Block::Text(text)) if text.kind == TextBlockKind::HeadingOrdinal(1)
        ));
        assert!(matches!(
            section.blocks.get(1),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Heading(1)
        ));
    }

    #[test]
    fn reflowable_direct_source_does_not_guess_a_split_heading_without_a_toc_match() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "split-toc-heading-negative-test".into(),
                metadata: Metadata {
                    title: "Direct".into(),
                    authors: Vec::new(),
                    languages: vec!["en".into()],
                    layout: RenditionLayout::Reflowable,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Chapter".into(),
                    content: SectionContent::Html(
                        "<p id=\"chapter-1\">1</p><p>A numbered body paragraph.</p>".into(),
                    ),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Chapter 1: A Different Title".into(),
                    href: "Text/section-1.xhtml#chapter-1".into(),
                    children: Vec::new(),
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Epub,
        )
        .unwrap();

        let section = source.parse_section(0).unwrap();
        assert!(matches!(
            section.blocks.first(),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Paragraph
        ));
        assert!(matches!(
            section.blocks.get(1),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Paragraph
        ));
    }

    #[test]
    fn pre_paginated_direct_source_does_not_infer_toc_headings() {
        let source = DirectBookSource::open(
            SourceBook {
                id: "fixed-toc-heading-test".into(),
                metadata: Metadata {
                    title: "Fixed".into(),
                    authors: Vec::new(),
                    languages: Vec::new(),
                    layout: RenditionLayout::PrePaginated,
                    ..Metadata::default()
                },
                sections: vec![SourceSection {
                    title: "Page 1".into(),
                    content: SectionContent::Html("<p id=\"title\">Title</p>".into()),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: vec![SourceTocEntry {
                    label: "Title".into(),
                    href: "Text/section-1.xhtml#title".into(),
                    children: Vec::new(),
                }],
                resources: Vec::new(),
                cover_path: None,
            },
            BookFormat::Pdf,
        )
        .unwrap();

        let section = source.parse_section(0).unwrap();
        assert!(matches!(
            section.blocks.first(),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Paragraph
        ));
    }
}
