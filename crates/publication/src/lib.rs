//! Format-neutral publication, resource, and locator contracts.

mod book_source;
mod fixed;
pub use fixed::*;
mod headings;
mod hierarchy;
pub use hierarchy::{heading_boundary, numbered_heading_rank, resolve_toc};
pub mod links;
pub mod media_notes;
pub mod media_references;
mod note_numbers;
pub use note_numbers::{is_note_symbol, split_note_number};
mod toc;
pub use headings::{heading_ordinal_key, is_heading_separator};
pub use toc::{TocMatch, toc_entry_for_href};

use std::fmt;
use std::borrow::Cow;
use std::sync::Arc;

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Stable identity for an imported publication, normally derived from its content hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PublicationId(String);

impl PublicationId {
    /// Creates a non-empty publication identity.
    pub fn new(value: impl Into<String>) -> Result<Self, PublicationError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(PublicationError::InvalidIdentifier);
        }
        Ok(Self(value))
    }

    /// Returns the serialized identity.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PublicationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Stable identity for a spine item inside one publication.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpineItemId(String);

impl SpineItemId {
    /// Creates a non-empty spine item identity.
    pub fn new(value: impl Into<String>) -> Result<Self, PublicationError> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(PublicationError::InvalidIdentifier);
        }
        Ok(Self(value))
    }

    /// Returns the serialized identity.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Canonical URL for a resource inside a publication.
///
/// This type never represents a file-system or network URL. Paths are decoded once, use `/`
/// separators, and cannot escape the publication root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PublicationUrl {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_web: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fragment: Option<String>,
}

impl PublicationUrl {
    /// External website target for link interaction only, never resource lookup.
    pub fn website(value: &str) -> Option<Self> {
        let value = value.trim();
        let host = value.split(['/', '?', '#', ':']).next().unwrap_or_default();
        let bare = !value.contains('@')
            && host.rsplit_once('.').is_some_and(|(name, suffix)| {
                !name.is_empty()
                    && name.split('.').all(|part| {
                        !part.is_empty()
                            && !part.starts_with('-')
                            && !part.ends_with('-')
                            && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    })
                    && matches!(
                        suffix.to_ascii_lowercase().as_str(),
                        "com"
                            | "org"
                            | "net"
                            | "edu"
                            | "gov"
                            | "cn"
                            | "io"
                            | "ai"
                            | "app"
                            | "dev"
                            | "info"
                            | "biz"
                            | "co"
                            | "uk"
                            | "de"
                            | "fr"
                            | "jp"
                            | "me"
                            | "tv"
                            | "xyz"
                            | "online"
                            | "site"
                    )
            });
        let value = if value.starts_with("www.") || value.starts_with("//") {
            format!(
                "https:{}",
                if value.starts_with("//") {
                    value.to_owned()
                } else {
                    format!("//{value}")
                }
            )
        } else if bare {
            format!("https://{value}")
        } else {
            value.to_owned()
        };
        let parsed = url::Url::parse(&value).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return None;
        }
        Some(Self {
            path: String::new(),
            fragment: None,
            external_web: Some(parsed.into()),
        })
    }

    pub fn website_url(&self) -> Option<&str> {
        self.external_web.as_deref()
    }

    /// Parses and canonicalizes a root-relative publication path.
    pub fn parse(value: &str) -> Result<Self, PublicationError> {
        Self::resolve_from_segments(&[], value)
    }

    /// An archive entry name is a decoded path, not a URI reference. In
    /// particular, a literal `%20` in a ZIP filename must remain `%20`.
    pub fn from_archive_path(value: &str) -> Result<Self, PublicationError> {
        Self::parse(&escape_path_delimiters(value))
    }

    /// Resolves a relative reference against this resource URL.
    pub fn resolve(&self, reference: &str) -> Result<Self, PublicationError> {
        if self.external_web.is_some() {
            return Err(PublicationError::ExternalUrl(self.to_string()));
        }
        if let Some(reference) = reference.strip_prefix('#') {
            let fragment = decode_component(reference)?;
            return Ok(Self {
                external_web: None,
                path: self.path.clone(),
                fragment: non_empty(fragment),
            });
        }

        let segments = self.path.split('/').collect::<Vec<_>>();
        let base = segments
            .split_last()
            .map_or(&[][..], |(_, directory)| directory);
        Self::resolve_from_segments(base, reference)
    }

    /// Returns the canonical archive path without its fragment.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the decoded fragment, if present.
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Returns a copy without a fragment for resource lookup.
    #[must_use]
    pub fn resource_url(&self) -> Self {
        Self {
            external_web: self.external_web.clone(),
            path: self.path.clone(),
            fragment: None,
        }
    }

    fn resolve_from_segments(base: &[&str], value: &str) -> Result<Self, PublicationError> {
        let (raw_path, raw_fragment) = value
            .split_once('#')
            .map_or((value, None), |parts| (parts.0, Some(parts.1)));
        let raw_path = raw_path.split_once('?').map_or(raw_path, |parts| parts.0);
        if raw_path.starts_with('/') || raw_path.starts_with('\\') {
            return Err(PublicationError::InvalidPublicationUrl(value.to_owned()));
        }
        if looks_like_external_scheme(raw_path) {
            return Err(PublicationError::ExternalUrl(value.to_owned()));
        }

        let decoded = decode_component(raw_path)?;
        if decoded.contains('\\') || decoded.contains('\0') {
            return Err(PublicationError::InvalidPublicationUrl(value.to_owned()));
        }

        let mut segments = base.iter().map(ToString::to_string).collect::<Vec<_>>();
        for segment in decoded.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    if segments.pop().is_none() {
                        return Err(PublicationError::PathEscapesRoot(value.to_owned()));
                    }
                }
                other => segments.push(other.to_owned()),
            }
        }
        if segments.is_empty() {
            return Err(PublicationError::InvalidPublicationUrl(value.to_owned()));
        }
        let fragment = raw_fragment
            .map(decode_component)
            .transpose()?
            .and_then(non_empty);
        Ok(Self {
            external_web: None,
            path: segments.join("/"),
            fragment,
        })
    }
}

impl fmt::Display for PublicationUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(url) = &self.external_web {
            return formatter.write_str(url);
        }
        formatter.write_str(&escape_path_delimiters(&self.path))?;
        if let Some(fragment) = &self.fragment {
            formatter.write_str("#")?;
            if fragment.contains('%') { formatter.write_str(&fragment.replace('%', "%25"))?; }
            else { formatter.write_str(fragment)?; }
        }
        Ok(())
    }
}

fn escape_path_delimiters(value: &str) -> Cow<'_, str> {
    if value.bytes().any(|b| matches!(b, b'%' | b'#' | b'?')) {
        Cow::Owned(value.replace('%', "%25").replace('#', "%23").replace('?', "%3F"))
    } else { Cow::Borrowed(value) }
}

/// Normalized metadata used by the shelf and reader.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    /// Primary title in display form.
    pub title: String,
    /// Ordered contributors that authored the publication.
    pub authors: Vec<String>,
    /// BCP 47 language tags declared by the publication.
    pub languages: Vec<String>,
    /// Package-level rendition layout.
    pub layout: RenditionLayout,
    /// Optional package metadata, retained without changing the display title.
    #[serde(default, skip_serializing_if = "MetadataDetails::is_empty")]
    pub details: MetadataDetails,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataDetails {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub titles: Vec<MetadataTitle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributors: Vec<Contributor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subjects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_position: Option<String>,
}
impl MetadataDetails {
    pub fn is_empty(&self) -> bool { self == &Self::default() }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataTitle {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contributor {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_as: Option<String>,
}

impl Metadata {
    /// Resolves one publication-wide writing-system hint for reader typography.
    /// Declared BCP 47 metadata wins; the title is only inspected when no
    /// declared language can be mapped to a supported writing system.
    pub fn writing_system(&self) -> WritingSystem {
        self.languages
            .iter()
            .find_map(|language| writing_system_from_language_tag(language))
            .unwrap_or_else(|| writing_system_from_title(&self.title))
    }
}

/// Coarse publication-wide writing system used for typography defaults.
///
/// This is deliberately a rendering hint rather than normalized metadata: an
/// inferred title script must not be persisted as the publication language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WritingSystem {
    Cjk,
    Latin,
    Other,
    #[default]
    Unknown,
}

/// Package-level rendition layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RenditionLayout {
    /// Content is laid out according to the reader viewport.
    #[default]
    Reflowable,
    /// Content documents declare fixed page dimensions.
    PrePaginated,
}

/// A resource declared by a publication manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Canonical resource URL.
    pub href: PublicationUrl,
    /// Declared media type.
    pub media_type: String,
    /// EPUB manifest properties.
    pub properties: Vec<String>,
}

/// One ordered content document in the publication spine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpineItem {
    /// Stable identity, normally the OPF manifest ID.
    pub id: SpineItemId,
    /// Canonical content document URL.
    pub href: PublicationUrl,
    /// Declared media type.
    pub media_type: String,
    /// Whether this item is part of the normal linear reading order.
    pub linear: bool,
    /// EPUB manifest and spine properties.
    pub properties: Vec<String>,
}

/// Internal spine property used when a source format can identify an entire
/// authored resource as a Notes/Endnotes section before parsing its contents.
///
/// Keeping this hint on the lightweight reading-order descriptor lets reader
/// modes omit that destination without eagerly parsing a potentially large
/// notes document. Source wrappers that clone a [`Book`] retain the semantic
/// hint automatically.
pub const NOTE_SECTION_PROPERTY: &str = "rebook-note-section";

/// Internal spine property for storage chunks in one continuous content flow.
/// Content before the first TOC anchor continues the preceding reading unit;
/// it is not a prelude belonging to the next heading. Authored chapter files
/// should not carry this hint merely because they have introductory content.
pub const CONTINUATION_SECTION_PROPERTY: &str = "rebook-continuation-section";

impl SpineItem {
    /// Returns whether this complete reading-order resource is an authored
    /// Notes/Endnotes section rather than ordinary prose containing local notes.
    pub fn is_note_section(&self) -> bool {
        self.properties
            .iter()
            .any(|property| property == NOTE_SECTION_PROPERTY)
    }
}

/// Hierarchical table-of-contents entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    /// Human-readable navigation label.
    pub label: String,
    /// Target URL, when the entry is navigable.
    pub href: Option<PublicationUrl>,
    /// Nested entries.
    pub children: Vec<Self>,
}

/// Navigation beyond the chapter TOC, retained independently of reader UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigationMetadata {
    #[serde(default)]
    pub page_list: Vec<TocEntry>,
    #[serde(default)]
    pub landmarks: Vec<Landmark>,
    #[serde(default)]
    pub page_progression: Option<TextDirection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landmark {
    pub kinds: Vec<String>,
    pub label: String,
    pub href: PublicationUrl,
}

/// Describes where the currently exposed table of contents came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TableOfContentsOrigin {
    /// Navigation authored by the publication.
    #[default]
    Embedded,
    /// A mechanical reading-order fallback created by the parser.
    Fallback,
    /// Navigation generated and confirmed by the user.
    Generated,
}

/// Promotes the children of a single top-level TOC entry by one level.
///
/// This is a structural presentation rule: a sole parent adds no distinction
/// at the first navigation level. It deliberately does not inspect labels or
/// recursively flatten deeper groups.
pub fn promote_single_toc_root(mut entries: Vec<TocEntry>) -> Vec<TocEntry> {
    if entries.len() == 1 && !entries[0].children.is_empty() {
        return entries.pop().map_or_else(Vec::new, |root| root.children);
    }
    entries
}

/// Fully loaded resource returned through the publication boundary.
#[derive(Debug, Clone)]
pub struct Resource {
    /// Canonical resource URL.
    pub href: PublicationUrl,
    /// Manifest or detected media type.
    pub media_type: String,
    /// Immutable uncompressed bytes.
    pub bytes: Arc<[u8]>,
}

/// Decoded RGBA image supplied by formats that already rasterize their pages.
///
/// This lets fixed-layout formats avoid encoding a temporary image only for the
/// layout engine to decode it immediately afterwards.
#[derive(Debug, Clone)]
pub struct RasterResource {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Immutable row-major RGBA8 pixels.
    pub pixels: Arc<[u8]>,
}

/// Pixel dimensions of a fixed-layout page that can be queried without
/// decoding or rasterizing the page itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedPageDimensions {
    pub width: u32,
    pub height: u32,
}

/// Format-neutral description returned before individual sections are parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    /// Stable identity derived from the source publication.
    pub id: PublicationId,
    /// Normalized package metadata.
    pub metadata: Metadata,
    /// Canonical cover resource, when declared by the publication.
    pub cover: Option<PublicationUrl>,
    /// Ordered reflowable sections.
    pub sections: Vec<SpineItem>,
    /// Hierarchical navigation entries.
    pub table_of_contents: Vec<TocEntry>,
}

impl Book {
    /// TXT chapters may move after heading detection improves. Paragraph nodes
    /// retain the byte position within the same decoded publication.
    pub fn txt_section_for(&self, anchor:&SourceAnchor) -> Option<usize> {
        anchor.spine.as_str().strip_prefix("txt-")?.parse::<usize>().ok()?;
        let offset=anchor.node.strip_prefix('p')?.parse::<usize>().ok()?;
        let first=self.sections.first()?;
        if first.media_type!="text/plain" || !first.id.as_str().starts_with("txt-"){return None;}
        self.sections.partition_point(|s|s.id.as_str().strip_prefix("txt-")
            .and_then(|start|start.parse::<usize>().ok()).is_some_and(|start|start<=offset)).checked_sub(1)
    }

    pub fn rebind_txt_anchor(&self, anchor:&mut SourceAnchor) {
        if let Some(i)=self.txt_section_for(anchor) {
            anchor.spine.clone_from(&self.sections[i].id);
        }
    }
}

/// Fully parsed, renderer-independent section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Section {
    /// Stable section identity.
    pub id: SpineItemId,
    /// Canonical source document URL.
    pub href: PublicationUrl,
    /// Semantic reading blocks in source order.
    pub blocks: Vec<Block>,
    /// Authored fragment identifiers resolved to stable Reading IR positions.
    #[serde(default)]
    pub anchors: Vec<SectionAnchor>,
}

/// One authored HTML/XML fragment identifier and its normalized source position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionAnchor {
    /// Printed-page location, independent of dynamic pagination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_label: Option<String>,
    /// Decoded value of the source element's `id` or legacy `name` attribute.
    pub fragment: String,
    /// Stable position of the first rendered block at or after that element.
    pub source: SourceAnchor,
}

/// Normalized reading block. It intentionally contains no DOM or renderer types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Block {
    /// Reflowable text content.
    Text(TextBlock),
    /// Quoted prose and its optional attribution, kept as one semantic unit.
    Quote(QuoteBlock),
    /// Structured rows and cells from an authored table.
    Table(TableBlock),
    /// Raster or vector image resource.
    Image(ImageBlock),
    /// One or more authored images and their semantic caption.
    Figure(FigureBlock),
    /// A semantic footnote definition or a larger authored notes section.
    Note(NoteBlock),
    /// Authored spacing, rule, or decorative image separating body prose.
    Separator(SeparatorBlock),
    /// Authored standalone line break between block elements.
    LineBreak,
    /// Explicit page boundary requested by the source.
    PageBreak,
}

impl Block {
    /// All selectable text in stable reading order, including composite bodies.
    pub fn text_blocks(&self) -> Box<dyn Iterator<Item = &TextBlock> + '_> {
        match self {
            Self::Text(text) => Box::new(std::iter::once(text)),
            Self::Quote(quote) => Box::new(quote.body.iter().chain(quote.attribution.iter())),
            Self::Table(table) => Box::new(table.text_blocks()),
            Self::Figure(figure) => Box::new(figure.text_blocks()),
            Self::Note(note) => Box::new(note.blocks.iter().flat_map(Self::text_blocks)),
            _ => Box::new(std::iter::empty()),
        }
    }

    pub fn text_blocks_mut(&mut self) -> Box<dyn Iterator<Item = &mut TextBlock> + '_> {
        match self {
            Self::Text(text) => Box::new(std::iter::once(text)),
            Self::Quote(quote) => {
                Box::new(quote.body.iter_mut().chain(quote.attribution.iter_mut()))
            }
            Self::Table(table) => Box::new(table.text_blocks_mut()),
            Self::Figure(figure) => Box::new(figure.text_blocks_mut()),
            Self::Note(note) => Box::new(note.blocks.iter_mut().flat_map(Self::text_blocks_mut)),
            _ => Box::new(std::iter::empty()),
        }
    }
    /// Returns whether this block belongs to an EPUB footnote definition.
    pub fn is_footnote_definition(&self) -> bool {
        match self {
            Self::Text(block) => block.kind.is_footnote_definition(),
            Self::Quote(quote) => quote
                .body
                .iter()
                .chain(quote.attribution.iter())
                .any(|block| block.kind.is_footnote_definition()),
            Self::Table(table) => table
                .text_blocks()
                .any(|text| text.kind.is_footnote_definition()),
            Self::Figure(figure) => figure
                .text_blocks()
                .any(|caption| caption.kind.is_footnote_definition()),
            Self::Note(_) => true,
            Self::Image(_) | Self::Separator(_) | Self::LineBreak | Self::PageBreak => false,
        }
    }
}

/// Semantic role of a grouped note block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoteBlockKind {
    /// One footnote or endnote definition, potentially spanning several blocks.
    Definition,
    /// A complete authored Notes/Endnotes region, including its title and subsections.
    Section,
}

/// A grouped note region that preserves the authored blocks and their source order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteBlock {
    pub kind: NoteBlockKind,
    pub blocks: Vec<Block>,
    pub source: Option<SourceRange>,
}

/// A non-prose boundary retained semantically so reading modes can choose whether to show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeparatorBlock {
    /// Original symbol line, retained for publication-authored typesetting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<TextBlock>,
    pub kind: SeparatorKind,
    /// Quote-owned separators retain their authored rendering in every typesetting mode.
    #[serde(default)]
    pub in_quote: bool,
    /// Original image payload for decorative separators rendered by book-defined typesetting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageBlock>,
    /// Authored spacing retained for whitespace separators in book-defined typesetting.
    #[serde(default)]
    pub style: BlockStyle,
}

impl SeparatorBlock {
    pub fn spacing(style: BlockStyle) -> Self {
        Self {
            text: None,
            kind: SeparatorKind::Spacing,
            in_quote: false,
            image: None,
            style,
        }
    }

    pub fn rule() -> Self {
        Self {
            text: None,
            kind: SeparatorKind::Rule,
            in_quote: false,
            image: None,
            style: BlockStyle::default(),
        }
    }

    pub fn ornament(image: ImageBlock) -> Self {
        Self {
            text: None,
            kind: SeparatorKind::Ornament,
            in_quote: false,
            image: Some(image),
            style: BlockStyle::default(),
        }
    }

    pub fn rule_in_quote() -> Self {
        Self {
            text: None,
            kind: SeparatorKind::Rule,
            in_quote: true,
            image: None,
            style: BlockStyle::default(),
        }
    }
}

/// Visual form used by the source to express a semantic body separator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SeparatorKind {
    /// An authored symbol-only scene or section break.
    Symbols,
    /// An authored blank paragraph or equivalent vertical spacer.
    Spacing,
    /// An explicit empty CSS box, retained independently from decorative separators.
    AuthoredSpacing,
    /// A semantic or visual horizontal rule such as HTML `hr`.
    #[default]
    Rule,
    /// A small decorative image used between prose passages.
    Ornament,
}

/// A semantic quotation whose source remains attached to the quoted prose.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuoteBlock {
    /// One or more paragraphs that form the quotation body.
    pub body: Vec<TextBlock>,
    /// Optional source, credit, or attribution rendered after the body.
    pub attribution: Option<TextBlock>,
    /// Stable range spanning the complete authored quote container.
    pub source: Option<SourceRange>,
}

/// Semantic role of a text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextBlockKind {
    /// Ordinary paragraph.
    Paragraph,
    /// Heading with a one-based source level.
    Heading(u8),
    /// Ordinal or division label immediately preceding a heading, such as
    /// `1`, `Chapter 1`, or `Part II`.
    HeadingOrdinal(u8),
    /// Quoted prose.
    Blockquote,
    /// Source or credit attached to quoted prose.
    QuoteAttribution,
    /// Preformatted text.
    Preformatted,
    /// Text semantically attached to an authored figure.
    Caption,
    /// Content belonging to an EPUB footnote definition. Readers may keep this
    /// block available for note resolution while omitting it from the main flow.
    FootnoteDefinition,
    /// Ordered or unordered list item.
    ListItem {
        /// Whether numbering should be displayed.
        ordered: bool,
        /// One-based item number when ordered.
        ordinal: u32,
        /// Zero-based nesting depth within the containing list.
        #[serde(default)]
        depth: u8,
        /// Whether this item owns a visible marker. Some EPUB outlines encode
        /// nested items as marker-less paragraphs while retaining list depth.
        #[serde(default = "default_list_marker_visible")]
        marker_visible: bool,
    },
    /// A term introduced by an HTML definition list.
    DefinitionTerm {
        /// Zero-based nesting depth of the containing definition list.
        #[serde(default)]
        depth: u8,
    },
    /// A description associated with one or more definition terms.
    DefinitionDescription {
        /// Zero-based nesting depth of the containing definition list.
        #[serde(default)]
        depth: u8,
    },
}

impl TextBlockKind {
    /// Returns whether this text participates in an authored heading.
    pub const fn is_heading(self) -> bool {
        matches!(self, Self::Heading(_) | Self::HeadingOrdinal(_))
    }

    /// Returns the one-based source level for heading text.
    pub const fn heading_level(self) -> Option<u8> {
        match self {
            Self::Heading(level) | Self::HeadingOrdinal(level) => Some(level),
            _ => None,
        }
    }

    /// Returns whether this text is stored as the definition of a footnote.
    pub const fn is_footnote_definition(self) -> bool {
        matches!(self, Self::FootnoteDefinition)
    }
}

const fn default_list_marker_visible() -> bool {
    true
}

/// A block of styled inline content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    /// Semantic role.
    pub kind: TextBlockKind,
    /// Inline content after whitespace normalization.
    pub content: Vec<Inline>,
    /// Portable block style subset.
    pub style: BlockStyle,
    /// Stable source range for navigation and selection.
    pub source: Option<SourceRange>,
}

impl TextBlock {
    /// Retain the initial authored role through multiple recovery passes.
    pub fn set_unified_heading(&mut self, kind: TextBlockKind) {
        debug_assert!(kind.is_heading());
        if self.kind != kind {
            self.style.authored_kind.get_or_insert(self.kind);
            self.kind = kind;
        }
    }
}

/// A structured table kept independent from HTML and renderer details.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableBlock {
    /// Optional derived chart presentation. Authored cells always remain intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visualization: Option<TableVisualization>,
    /// Captions and explicit notes before the grid, in authored order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<TextBlock>,
    /// Captions and explicit notes after the grid, in authored order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<TextBlock>,
    /// Rows in authored order.
    pub rows: Vec<TableRow>,
    /// Stable source anchor for block-level navigation.
    pub source: Option<SourceRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableVisualization {
    /// First table in this logical group, including when this is a continuation.
    pub root: SourceRange,
    /// Immutable generated SVG; None for later members of a continued table.
    pub href: Option<PublicationUrl>,
    pub active: bool,
}

/// One authored table row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableRow {
    /// Cells in authored order. Grid coordinates are resolved from their spans by layout.
    pub cells: Vec<TableCell>,
}

/// One table cell with styled inline content and safe span metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableCell {
    /// Cell content represented by the same selectable text IR used by paragraphs.
    pub text: TextBlock,
    /// Authored horizontal alignment inherited by the cell or declared by its
    /// flattened block content. `None` lets the reader apply its table default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored_alignment: Option<TextAlignment>,
    /// Number of grid columns occupied by this cell.
    pub column_span: u16,
    /// Number of grid rows occupied by this cell.
    pub row_span: u16,
    /// Whether this cell originated from a semantic table header.
    pub header: bool,
}

/// Inline reading content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Inline {
    /// Styled Unicode text.
    Text(TextRun),
    /// A base text segment with a separate, non-prose pronunciation annotation.
    Ruby(Box<RubyRun>),
    /// LaTeX formula kept as semantic inline content for native layout.
    Math(MathRun),
    /// A small authored image that participates in the surrounding text line.
    Image(Box<InlineImageRun>),
    /// Forced line break.
    Break,
}

/// One paired ruby segment. Text extraction uses `base` only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RubyRun {
    pub base: Vec<TextRun>,
    pub annotation: Vec<TextRun>,
    #[serde(default)]
    pub below: bool,
}

impl RubyRun {
    pub fn base_text(&self) -> String {
        self.base.iter().map(|run| run.text.as_str()).collect()
    }

    pub fn source_char_len(&self) -> usize {
        self.base.iter().map(|run| run.text.chars().count()).sum()
    }
}

impl Inline {
    /// Authored prose runs, excluding ruby annotations and generated media.
    pub fn text_runs(&self) -> &[TextRun] {
        match self {
            Self::Text(run) => std::slice::from_ref(run),
            Self::Ruby(run) => &run.base,
            _ => &[],
        }
    }
}

/// Raster or vector image kept at its authored position inside a text block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InlineImageRun {
    /// Publication resource and portable image constraints.
    pub image: ImageBlock,
    /// Height relative to the reader's base font size. Layout preserves the
    /// intrinsic aspect ratio and scales this value with the surrounding text.
    pub size_scale: f32,
    /// Whether layout should derive the authored height from CSS pixel sizing or
    /// the resource's intrinsic pixel height. This keeps unstyled formula glyphs
    /// proportional to the surrounding reader font instead of assigning every
    /// image the same one-em height.
    #[serde(default)]
    pub intrinsic_sizing: bool,
    /// Authored vertical alignment inside the surrounding text line.
    #[serde(default)]
    pub vertical_align: InlineImageAlignment,
    /// Whether the source explicitly marked this image as presentational.
    #[serde(default)]
    pub presentation: bool,
}

/// Portable subset of CSS `vertical-align` for inline replaced elements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InlineImageAlignment {
    #[default]
    Baseline,
    Middle,
    TextTop,
    TextBottom,
    Top,
    Bottom,
    Super,
    Sub,
}

/// An authored or recognized formula, independent of its rendering engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MathSource {
    Latex { latex: String },
    PresentationMathMl {
        mathml: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tex_annotation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback: Option<String>,
    },
}

impl MathSource {
    pub fn from_latex(latex: String) -> Self {
        Self::Latex { latex }
    }

    pub fn as_latex(&self) -> Option<&str> {
        match self {
            Self::Latex { latex } => Some(latex),
            Self::PresentationMathMl { tex_annotation, .. } => tex_annotation.as_deref(),
        }
    }

    pub fn readable_text(&self) -> &str {
        match self {
            Self::Latex { latex } => latex,
            Self::PresentationMathMl { fallback, tex_annotation, .. } => {
                fallback.as_deref().or(tex_annotation.as_deref()).unwrap_or_default()
            }
        }
    }

    pub fn copy_text(&self) -> &str {
        self.as_latex().unwrap_or_else(|| self.readable_text())
    }

    pub fn source_bytes(&self) -> usize {
        match self {
            Self::Latex { latex } => latex.len(),
            Self::PresentationMathMl { mathml, tex_annotation, fallback } => {
                mathml.len()
                    + tex_annotation.as_ref().map_or(0, String::len)
                    + fallback.as_ref().map_or(0, String::len)
            }
        }
    }
}

/// A formula embedded in a text block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MathRun {
    /// Original styled text for an AI-generated formula; absent for authored math.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Vec<TextRun>>,
    #[serde(flatten)]
    pub source: MathSource,
    /// Whether the author requested display-style math.
    pub display: bool,
    /// Font-size multiplier inherited from the surrounding text.
    pub size_scale: f32,
}

impl MathRun {
    pub fn original_text(&self) -> Option<String> {
        self.original
            .as_ref()
            .map(|runs| runs.iter().map(|run| run.text.as_str()).collect())
    }
    pub fn source_char_len(&self) -> usize {
        self.original.as_ref().map_or(0, |runs| {
            runs.iter().map(|run| run.text.chars().count()).sum()
        })
    }
}

/// Styled text span with an optional link target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextRun {
    /// Normalized text.
    pub text: String,
    /// Portable inline style subset.
    pub style: TextStyle,
    /// Resolved link target.
    pub link: Option<PublicationUrl>,
}

/// Image block referencing a publication resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageBlock {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoration: Option<Arc<AuthoredBox>>,
    /// Derived faithful Unicode transcription; the authored image remains available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_text: Option<ImageText>,
    /// Vision confirmed a formula, even if transcription was unreadable.
    #[serde(default)]
    pub formula_image: bool,
    /// Validated AI transcription; the original resource remains authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<ImageFormula>,
    /// Canonical image URL.
    pub href: PublicationUrl,
    /// Alternative text.
    pub alt: String,
    /// Author sizing constraints normalized from attributes and CSS.
    pub style: ImageStyle,
    /// Stable source range.
    pub source: Option<SourceRange>,
    /// Optional text geometry for fixed-layout pages such as PDF documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_layer: Option<FixedPageTextLayer>,
}

impl TableBlock {
    /// All selectable text in reading order, including captions and notes.
    pub fn text_blocks(&self) -> impl Iterator<Item = &TextBlock> {
        self.before
            .iter()
            .chain(
                self.rows
                    .iter()
                    .flat_map(|row| &row.cells)
                    .map(|cell| &cell.text),
            )
            .chain(self.after.iter())
    }

    pub fn text_blocks_mut(&mut self) -> impl Iterator<Item = &mut TextBlock> {
        self.before
            .iter_mut()
            .chain(
                self.rows
                    .iter_mut()
                    .flat_map(|row| &mut row.cells)
                    .map(|cell| &mut cell.text),
            )
            .chain(self.after.iter_mut())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFormula {
    pub latex: String,
    /// Number transcribed from the image, not an existing HTML equation label.
    pub equation_number: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageText {
    pub text: String,
    /// Script/character examples must not be rewritten by translation.
    #[serde(default)]
    pub literal: bool,
    #[serde(skip)]
    pub translated: Option<String>,
}

impl ImageText {
    pub fn display_text(&self) -> &str {
        self.translated.as_deref().unwrap_or(&self.text)
    }
}

/// An authored image figure kept together with its caption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FigureBlock {
    /// Ordered structured content for figures authored as text, lists or grids.
    /// Includes their caption/credit blocks in authored order; legacy image
    /// figures continue to use `images` and `captions` without duplication.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<Block>,
    /// Images in authored order. The first image is the primary interaction target.
    pub images: Vec<ImageBlock>,
    /// Caption paragraphs in authored order.
    pub captions: Vec<TextBlock>,
    /// Whether the caption was authored before or after the images.
    pub caption_position: CaptionPosition,
    /// Authored outer spacing retained for book-defined typesetting.
    #[serde(default)]
    pub style: BlockStyle,
    /// Stable source anchor for navigation and citation.
    pub source: Option<SourceRange>,
}

impl FigureBlock {
    pub fn text_blocks(&self) -> impl Iterator<Item = &TextBlock> {
        self.body.iter().flat_map(Block::text_blocks).chain(self.captions.iter())
    }

    pub fn text_blocks_mut(&mut self) -> impl Iterator<Item = &mut TextBlock> {
        self.body.iter_mut().flat_map(Block::text_blocks_mut).chain(self.captions.iter_mut())
    }

    /// Outer captions/credits only; captions inside a grid stay in the grid.
    pub fn caption_blocks(&self) -> impl Iterator<Item = &TextBlock> {
        self.captions.iter().chain(self.body.iter().filter_map(|block| match block {
            Block::Text(text) if matches!(text.kind, TextBlockKind::Caption | TextBlockKind::QuoteAttribution) =>
                {
                    Some(text)
                }
                _ => None,
        }))
    }
}

/// Authored placement of a figure caption relative to its images.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptionPosition {
    Before,
    #[default]
    After,
    /// A leading caption group and trailing notes, split at this source index.
    Split(usize),
}

/// Searchable and selectable text attached to one fixed-layout image page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPageTextLayer {
    /// Coordinate-space width used by all span rectangles.
    pub width: f32,
    /// Coordinate-space height used by all span rectangles.
    pub height: f32,
    /// Extracted page text in logical reading order.
    pub text: String,
    /// Source character ranges and their fixed-page rectangles.
    pub spans: Vec<FixedPageTextSpan>,
    /// Optional replacement text painted back into the original fixed page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<FixedPageTextReplacement>,
}

/// Replacement text and its repaint region in fixed-page coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPageTextReplacement {
    pub segments: Vec<FixedPageTextReplacementSegment>,
}

/// One translated fragment repainted over its original fixed-page region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPageTextReplacementSegment {
    pub text: String,
    pub rect: FixedPageTextRect,
    /// Character offset of this fragment in the translated page text.
    pub source_offset: u64,
}

/// One source-backed fragment in a fixed page text layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPageTextSpan {
    /// Unicode scalar range within [`FixedPageTextLayer::text`].
    pub char_range: std::ops::Range<u64>,
    /// Fragment rectangle in the text layer's coordinate space.
    pub rect: FixedPageTextRect,
}

/// Axis-aligned rectangle in fixed-page coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FixedPageTextRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A portable image length resolved by layout against the containing column.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ImageLength {
    /// Absolute CSS pixels.
    Pixels(f32),
    /// Fraction of the containing width or height, where `1.0` is 100%.
    Fraction(f32),
}

impl ImageLength {
    /// Resolves this value against one containing dimension.
    pub fn resolve(self, containing: f32) -> f32 {
        match self {
            Self::Pixels(value) => value,
            Self::Fraction(value) => containing * value,
        }
    }
}

/// Reflowable image sizing subset modeled after the rebook text-image IR.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageStyle {
    /// Physical CSS float side; absent for ordinary media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_right: Option<bool>,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub float_gap: f32,
    /// Inset between the outer image edge and the containing column.
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub float_outer: f32,
    pub width: Option<ImageLength>,
    pub height: Option<ImageLength>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<ImageLength>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<ImageLength>,
    pub max_width: Option<ImageLength>,
    pub max_height: Option<ImageLength>,
    /// Effective containing block retained when HTML wrappers are flattened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_width: Option<ImageContainerWidth>,
    /// Definite containing height; absent for ordinary content-sized blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_height: Option<ImageContainerWidth>,
    /// Authored overflow clipping, separate from percentage sizing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_width: Option<ImageContainerWidth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_height: Option<ImageContainerWidth>,
    /// Block spacing before the image, inherited from an image-only container when present.
    #[serde(default)]
    pub margin_before: f32,
    /// Block spacing after the image, inherited from an image-only container when present.
    #[serde(default)]
    pub margin_after: f32,
}

/// A containing width limited by a percentage, absolute pixels, or both.
/// Nested percentages and max-width declarations compose without knowing the
/// reader viewport. When both limits are present, the smaller one wins.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ImageContainerWidth {
    pub fraction: Option<f32>,
    pub pixels: Option<f32>,
}

impl ImageContainerWidth {
    pub fn resolve(self, containing: f32) -> f32 {
        match (self.fraction, self.pixels) {
            (Some(fraction), Some(pixels)) => (containing * fraction).min(pixels),
            (Some(fraction), None) => containing * fraction,
            (None, Some(pixels)) => pixels,
            (None, None) => containing,
        }
    }
}

/// RGBA color stored without renderer coupling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

impl Rgba {
    /// Opaque black, used for inherited body text.
    pub const BLACK: Self = Self {
        red: 0,
        green: 0,
        blue: 0,
        alpha: 255,
    };
}

impl Default for Rgba {
    fn default() -> Self {
        Self::BLACK
    }
}

/// Theme-aware colors produced by worker-owned syntax recognition.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SyntaxColors {
    pub light: Rgba,
    pub dark: Rgba,
}

/// Authored floating initial, kept apart from ordinary inline emphasis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCap {
    pub right: bool,
    /// Combined physical margin and padding (top, right, bottom, left), in reader ems.
    pub insets: [f32; 4],
    pub line_height: f32,
    /// Size without the initial when there is no room for the authored float.
    pub ordinary_scale: f32,
}

/// Renderer-independent inline presentation and semantic subset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paint: Option<InlinePaint>,
    /// CSS pixels, or a fraction of the reader's base size for font-relative units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<ImageLength>,
    #[serde(default)]
    pub ruby_align: RubyAlign,
    /// Derived syntax colors; never change authored text or durable offsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syntax_colors: Option<SyntaxColors>,
    /// Derived, explicit media-link semantics; color alone never makes text clickable.
    #[serde(skip)]
    pub media_reference: Option<media_references::MediaKind>,
    /// Display-only provenance: translated prose may only link media numbers
    /// present in its source. Never persist this restriction into authored IR.
    #[serde(skip)]
    pub suppress_media_references: bool,
    /// Recognized inline bibliographic citation, numbered within its source paragraph.
    /// The text run retains the original text; only layout collapses its presentation.
    #[serde(default)]
    pub inline_citation: u32,
    /// Derived display ordinal within a semantic block; inline_citation remains
    /// the source-paragraph identity used by translation and click targets.
    #[serde(skip)]
    pub citation_number: u32,
    /// Derived display ordinal within the enclosing semantic block.
    #[serde(skip)]
    pub footnote_number: u32,
    /// Display language override for translated text; None retains book defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_writing_system: Option<WritingSystem>,
    pub bold: bool,
    /// Explicit local emphasis, distinct from a book's default bold typography.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold_emphasis: bool,
    /// Derived from a bounded source-wide typography profile; authored bold stays intact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_bold: bool,
    pub italic: bool,
    /// Semantic stress emphasis originating from HTML `<em>`.
    #[serde(default)]
    pub emphasis: bool,
    /// Semantic alternate voice or term originating from HTML `<i>`.
    #[serde(default)]
    pub alternate_voice: bool,
    /// Authored work-title or citation semantics, usually originating from
    /// HTML `<cite>`. This remains independent from italic presentation so it
    /// can survive translation and CSS normalization.
    #[serde(default)]
    pub citation: bool,
    pub underline: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strikethrough: bool,
    /// Scale relative to the reader's base font size.
    pub size_scale: f32,
    /// Computed CSS keyword size from the source. Unified layout does not use
    /// this absolute size to override its semantic block sizes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword_size_scale: Option<f32>,
    /// Authored inline size relative to its containing text block. Block-level
    /// and inherited container sizes are excluded, as are baseline defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_size_scale: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_cap: Option<DropCap>,
    pub color: Rgba,
    /// Vertical placement relative to the surrounding text baseline.
    #[serde(default)]
    pub baseline: TextBaseline,
    /// Semantic role of the surrounding link, when this run is linked.
    #[serde(default)]
    pub link_role: LinkRole,
    /// Semantic role carried by inline content independently of links.
    #[serde(default)]
    pub inline_role: InlineRole,
    /// Nearest authored language relevant to language-sensitive typography.
    #[serde(default)]
    pub language: TextLanguage,
    /// Authored CSS hyphenation policy inherited by this run.
    #[serde(default)]
    pub hyphenation: HyphenationMode,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            tracking: None,
            paint: None,
            ruby_align: RubyAlign::default(),
            syntax_colors: None,
            suppress_media_references: false,
            media_reference: None,
            inline_citation: 0,
            citation_number: 0,
            footnote_number: 0,
            display_writing_system: None,
            bold: false,
            bold_emphasis: false,
            body_bold: false,
            italic: false,
            emphasis: false,
            alternate_voice: false,
            citation: false,
            underline: false,
            strikethrough: false,
            size_scale: 1.0,
            keyword_size_scale: None,
            inline_size_scale: None,
            drop_cap: None,
            color: Rgba::BLACK,
            baseline: TextBaseline::Normal,
            link_role: LinkRole::Normal,
            inline_role: InlineRole::Normal,
            language: TextLanguage::Unspecified,
            hyphenation: HyphenationMode::Auto,
        }
    }
}

/// Compact language hint used by the first dictionary-backed hyphenation pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextLanguage {
    #[default]
    Unspecified,
    English,
    EnglishUs,
    EnglishGb,
    Other,
    Spanish,
    Portuguese,
    PortugueseBrazil,
    PortuguesePortugal,
    French,
    Japanese,
    Russian,
    German,
    Chinese,
    SimplifiedChinese,
    TraditionalChinese,
}

mod language;
pub use language::{fold_for_match, fold_with_offsets};

/// CSS-compatible automatic hyphenation policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HyphenationMode {
    None,
    Manual,
    #[default]
    Auto,
}

/// Semantic role carried by inline publication content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlineRole {
    #[default]
    Normal,
    /// An inline footnote whose body is embedded directly in the prose.
    Footnote,
    /// A printed-page number; retained in book style and omitted from unified prose.
    PageMarker,
}

/// Semantic role carried by an inline publication link.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkRole {
    /// An ordinary hyperlink or cross-reference.
    #[default]
    Normal,
    /// A reference from authored prose to a footnote definition.
    FootnoteReference,
    /// A return link from a footnote definition to its prose reference.
    FootnoteBacklink,
}

/// Semantic baseline placement for inline text such as footnote references.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextBaseline {
    #[default]
    Normal,
    Superscript,
    Subscript,
}

/// Text alignment supported by the native layout engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextAlignment {
    #[default]
    Start,
    Center,
    End,
    Justify,
}

/// Paragraph base direction; Auto uses the first strong character.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextDirection {
    #[default]
    Auto,
    Ltr,
    Rtl,
}

/// Portable block style subset, expressed in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListMarkerFormat { LowerAlpha, UpperAlpha,
}

/// Whitespace preservation belongs to Preformatted. This role never follows
/// from the font, the caption, or the presence of highlighting colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodeRole {
    /// A standalone code element in an otherwise ordinary paragraph.
    Candidate,
    /// The author or semantic layout identified this block as code.
    Confirmed,
}

mod decoration;
pub use decoration::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockStyle {
    /// Original role before title recovery, used only for authored presentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored_kind: Option<TextBlockKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoration: Option<Arc<AuthoredBox>>,
    /// Scalars in an authored floating label, or in its joined display prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating_label: Option<u32>,
    /// Clear an authored side float before this block: 1 left, 2 right, 3 both.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub clear_floats: u8,
    /// Right-floated, authored label of a standalone equation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub right_equation_number: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_role: Option<CodeRole>,
    /// Keep authored URL text visible inside technical/quotation groups.
    #[serde(default)]
    pub literal_links: bool,
    /// Ephemeral marker association for a bilingual companion without a source range.
    #[serde(skip)]
    pub reference_owner: Option<u64>,
    /// Inherited paragraph direction, independent of its displayed text.
    #[serde(default)]
    pub direction: TextDirection,
    /// Whether start/end alignment follows direction rather than physical edges.
    #[serde(default = "default_logical_alignment")]
    pub logical_alignment: bool,
    /// Source-local identity of the outermost authored container or recovered list.
    /// Absent for legacy paragraph lists and older serialized content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_group: Option<u64>,
    /// Source-local identity of an authored container of ordinary paragraphs.
    /// Retains paragraph boundaries and individual alignment after DOM flattening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_group: Option<u64>,
    /// Source text scalars occupied by an inferred, already authored list marker.
    /// Inline marker images have zero source length. Retain the original content
    /// so saved locations, selections and translations use unchanged offsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored_list_marker: Option<u32>,
    /// Authored alphabetic numbering is meaningful in examples and nested lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_marker_format: Option<ListMarkerFormat>,
    pub align: TextAlignment,
    /// Horizontal alignment explicitly supplied by the publication. This stays
    /// `None` when `align` only contains the reader/parser default, allowing
    /// unified typesetting to distinguish authored intent from fallback style.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored_alignment: Option<TextAlignment>,
    /// A table heading can be authored as a data cell in a thead or with an
    /// ARIA header role. Preserve its alignment without changing its styling.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_table_alignment: bool,
    /// Alignment recommended by a semantic overlay for unified typesetting.
    /// Kept separate from authored styles so book-mode rendering retains them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_alignment: Option<TextAlignment>,
    pub margin_before: f32,
    pub margin_after: f32,
    /// A structural line break follows this block. Layout engines should retain
    /// one additional blank line even when normalizing authored paragraph gaps.
    #[serde(default)]
    pub hard_break_after: bool,
    /// Flattened CSS margin/padding on the inline-start edge, in pixels.
    #[serde(default)]
    pub margin_start: f32,
    /// Inline-start margin/padding expressed as a fraction of the content width.
    #[serde(default)]
    pub margin_start_fraction: f32,
    pub indent: f32,
    pub line_height: f32,
    /// Apply the paragraph indent after each semantic sentence break.
    #[serde(default)]
    pub sentence_indents: bool,
    /// Sentence breaks were inserted into continuous prose. Keep the leading
    /// sentence's existing wrapping and spacing when displaying the split view.
    #[serde(default)]
    pub preserve_sentence_prefix: bool,
}

impl Default for BlockStyle {
    fn default() -> Self {
        Self {
            authored_kind: None,
            decoration: None,
            floating_label: None,
            clear_floats: 0,
            right_equation_number: false,
            code_role: None,
            literal_links: false,
            reference_owner: None,
            paragraph_group: None,
            direction: TextDirection::Auto,
            logical_alignment: true,
            list_group: None,
            authored_list_marker: None,
            list_marker_format: None,
            align: TextAlignment::Start,
            authored_alignment: None,
            keep_table_alignment: false,
            semantic_alignment: None,
            margin_before: 0.0,
            margin_after: 16.0,
            hard_break_after: false,
            margin_start: 0.0,
            margin_start_fraction: 0.0,
            indent: 0.0,
            line_height: 1.5,
            sentence_indents: false,
            preserve_sentence_prefix: false,
        }
    }
}

fn is_zero_u8(n: &u8) -> bool { *n == 0 }
fn is_zero_f32(n: &f32) -> bool { *n == 0.0 }

fn default_logical_alignment() -> bool {
    true
}

/// A validated symbol definition attached to a displayed formula.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FormulaNote {
    pub symbol: String,
    pub meaning: String,
    pub unit: String,
}

pub use book_source::BookSource;

/// Source position shared by DOM, semantic blocks, and layout fragments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAnchor {
    /// Spine item containing the source node.
    pub spine: SpineItemId,
    /// Deterministic node identifier assigned during document parsing.
    pub node: String,
    /// Unicode scalar offset within the node's normalized text.
    pub text_offset: u64,
}

/// Half-open source range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRange {
    /// Inclusive start anchor.
    pub start: SourceAnchor,
    /// Exclusive end anchor.
    pub end: SourceAnchor,
}

/// Text quote used to recover a location when structural anchors no longer match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextQuote {
    /// Text immediately before the selected text.
    pub before: String,
    /// Selected or highlighted text.
    pub highlight: String,
    /// Text immediately after the selected text.
    pub after: String,
}

/// Versioned durable reading location.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocatorV1 {
    /// Serialization model version.
    pub version: u8,
    /// Publication to which the locator belongs.
    pub publication_id: PublicationId,
    /// Content document containing the location.
    pub href: PublicationUrl,
    /// Progression within the content document.
    pub progression: Option<f64>,
    /// Progression across the whole publication.
    pub total_progression: Option<f64>,
    /// Optional implementation-independent position index.
    pub position: Option<u64>,
    /// Precise source range when available.
    pub source: Option<SourceRange>,
    /// EPUB CFI relative to the current spine item.
    pub partial_cfi: Option<String>,
    /// Text quote fallback.
    pub text: Option<TextQuote>,
}

impl LocatorV1 {
    /// Current locator model version.
    pub const VERSION: u8 = 1;

    /// Creates a locator at the beginning of a resource.
    pub fn at_start(publication_id: PublicationId, href: PublicationUrl) -> Self {
        Self {
            version: Self::VERSION,
            publication_id,
            href,
            progression: Some(0.0),
            total_progression: None,
            position: None,
            source: None,
            partial_cfi: None,
            text: None,
        }
    }

    /// Validates version, finite progress values, and range bounds.
    pub fn validate(&self) -> Result<(), PublicationError> {
        if self.version != Self::VERSION {
            return Err(PublicationError::UnsupportedLocatorVersion(self.version));
        }
        for progression in [self.progression, self.total_progression]
            .into_iter()
            .flatten()
        {
            if !progression.is_finite() || !(0.0..=1.0).contains(&progression) {
                return Err(PublicationError::InvalidProgression(progression));
            }
        }
        Ok(())
    }
}

/// Errors shared across format-neutral publication boundaries.
#[derive(Debug, Error)]
pub enum PublicationError {
    /// An identifier was empty or otherwise unusable.
    #[error("publication identifier cannot be empty")]
    InvalidIdentifier,
    /// An internal URL was malformed.
    #[error("invalid publication URL: {0}")]
    InvalidPublicationUrl(String),
    /// A relative URL escaped the publication root.
    #[error("publication path escapes its root: {0}")]
    PathEscapesRoot(String),
    /// A network or file-system URL was passed to an internal resource API.
    #[error("external URL is not allowed in the publication resource API: {0}")]
    ExternalUrl(String),
    /// A percent-encoded URL was not valid UTF-8.
    #[error("publication URL is not valid UTF-8 after percent decoding: {0}")]
    InvalidUrlEncoding(String),
    /// A requested resource does not exist.
    #[error("publication resource was not found: {0}")]
    ResourceNotFound(String),
    /// Resource access exceeded a configured safety budget.
    #[error("publication resource limit exceeded: {0}")]
    ResourceLimit(String),
    /// Publication content did not satisfy its format requirements.
    #[error("invalid publication: {0}")]
    InvalidPublication(String),
    /// Locator schema version is not supported.
    #[error("unsupported locator version: {0}")]
    UnsupportedLocatorVersion(u8),
    /// A locator progression was not finite or fell outside 0..=1.
    #[error("invalid locator progression: {0}")]
    InvalidProgression(f64),
    /// A lower-level I/O operation failed.
    #[error("publication I/O failed: {0}")]
    Io(String),
}

fn decode_component(value: &str) -> Result<String, PublicationError> {
    percent_decode_str(value)
        .decode_utf8()
        .map(String::from)
        .map_err(|_| PublicationError::InvalidUrlEncoding(value.to_owned()))
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn looks_like_external_scheme(value: &str) -> bool {
    let candidate = value.split('/').next().unwrap_or_default();
    candidate
        .split_once(':')
        .is_some_and(|(scheme, _)| !scheme.is_empty() && scheme.chars().all(is_scheme_character))
}

fn is_scheme_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
}

fn writing_system_from_language_tag(language: &str) -> Option<WritingSystem> {
    let normalized = language.trim().replace('_', "-").to_ascii_lowercase();
    let language = TextLanguage::from_bcp47(&normalized);
    let mut subtags = normalized.split('-');
    let primary = subtags.next()?;
    if primary.is_empty() || primary == "und" {
        return None;
    }

    let remaining = subtags.collect::<Vec<_>>();
    if remaining
        .iter()
        .any(|subtag| matches!(*subtag, "hans" | "hant" | "jpan" | "kore"))
    {
        return Some(WritingSystem::Cjk);
    }
    if remaining.contains(&"latn") {
        return Some(WritingSystem::Latin);
    }

    let primary = language.tag().unwrap_or(primary).split('-').next()?;
    match primary {
        "zh" | "ja" | "ko" => Some(WritingSystem::Cjk),
        "af" | "ca" | "cs" | "cy" | "da" | "de" | "en" | "es" | "et" | "eu" | "fi" | "fr"
        | "ga" | "gd" | "gl" | "hr" | "hu" | "id" | "is" | "it" | "lt" | "lv" | "ms" | "mt"
        | "nl" | "no" | "pl" | "pt" | "ro" | "sk" | "sl" | "sq" | "sv" | "sw" | "tr" | "vi" => {
            Some(WritingSystem::Latin)
        }
        "ar" | "be" | "bg" | "el" | "fa" | "he" | "hi" | "mk" | "ru" | "sr" | "th" | "uk"
        | "ur" => Some(WritingSystem::Other),
        _ => None,
    }
}

fn writing_system_from_title(title: &str) -> WritingSystem {
    let (mut cjk, mut latin) = (0_u32, 0_u32);
    for character in title.chars() {
        if is_cjk_character(character) {
            cjk += 1;
        } else if is_latin_character(character) {
            latin += 1;
        }
    }

    let total = cjk + latin;
    if total < 2 {
        return WritingSystem::Unknown;
    }
    if cjk * 100 >= total * 60 {
        WritingSystem::Cjk
    } else if latin * 100 >= total * 60 {
        WritingSystem::Latin
    } else {
        WritingSystem::Unknown
    }
}

fn is_cjk_character(character: char) -> bool {
    matches!(
        character,
        '\u{1100}'..='\u{11ff}'
            | '\u{2e80}'..='\u{2fff}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{3130}'..='\u{318f}'
            | '\u{31a0}'..='\u{31ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7af}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{2fa1f}'
    )
}

fn is_latin_character(character: char) -> bool {
    character.is_alphabetic()
        && matches!(
            character,
            'A'..='Z'
                | 'a'..='z'
                | '\u{00c0}'..='\u{024f}'
                | '\u{1e00}'..='\u{1eff}'
                | '\u{ff21}'..='\u{ff3a}'
                | '\u{ff41}'..='\u{ff5a}'
        )
}

#[cfg(test)]
mod tests {
    use super::{
        LocatorV1, Metadata, PublicationError, PublicationId, PublicationUrl, WritingSystem,
    };

    #[test]
    fn resolves_and_normalizes_relative_publication_urls() {
        let base = PublicationUrl::parse("OPS/Text/chapter.xhtml").expect("valid base URL");
        let resolved = base
            .resolve("../Images/cover%20image.jpg#hero")
            .expect("valid relative URL");

        assert_eq!(resolved.path(), "OPS/Images/cover image.jpg");
        assert_eq!(resolved.fragment(), Some("hero"));
    }

    #[test]
    fn literal_archive_delimiters_round_trip_without_a_second_uri_decode() {
        for name in ["Images/cover%20literal.png", "Images/cover#1.png", "Images/question?.png"] {
            let href = PublicationUrl::from_archive_path(name).unwrap();
            assert_eq!(href.path(), name);
            assert_eq!(PublicationUrl::parse(&href.to_string()).unwrap(), href);
        }
        assert!(PublicationUrl::from_archive_path("../escape").is_err());
        assert_ne!(PublicationUrl::from_archive_path("%2e%2e/file").unwrap().path(), "../file");
    }

    #[test]
    fn rejects_paths_that_escape_the_publication_root() {
        let base = PublicationUrl::parse("chapter.xhtml").expect("valid base URL");
        let error = base
            .resolve("../../secret")
            .expect_err("path must be rejected");
        assert!(matches!(error, PublicationError::PathEscapesRoot(_)));
    }

    #[test]
    fn rejects_external_urls_in_resource_api() {
        let error = PublicationUrl::parse("https://example.com/book.css")
            .expect_err("external URL must be rejected");
        assert!(matches!(error, PublicationError::ExternalUrl(_)));
    }

    #[test]
    fn validates_locator_progressions() {
        let publication_id = PublicationId::new("sha256:book").expect("valid ID");
        let href = PublicationUrl::parse("OPS/chapter.xhtml").expect("valid URL");
        let mut locator = LocatorV1::at_start(publication_id, href);
        locator.total_progression = Some(1.1);

        assert!(matches!(
            locator.validate(),
            Err(PublicationError::InvalidProgression(_))
        ));
    }

    #[test]
    fn declared_language_takes_priority_over_title_script() {
        let metadata = Metadata {
            title: "系统之美".into(),
            languages: vec!["en-US".into()],
            ..Metadata::default()
        };

        assert_eq!(metadata.writing_system(), WritingSystem::Latin);
    }

    #[test]
    fn missing_language_falls_back_to_title_only() {
        let chinese = Metadata {
            title: "系统之美".into(),
            authors: vec!["Donella Meadows".into()],
            ..Metadata::default()
        };
        let english = Metadata {
            title: "Thinking in Systems".into(),
            authors: vec!["梅多斯".into()],
            ..Metadata::default()
        };

        assert_eq!(chinese.writing_system(), WritingSystem::Cjk);
        assert_eq!(english.writing_system(), WritingSystem::Latin);
    }

    #[test]
    fn ambiguous_or_insufficient_title_script_stays_unknown() {
        let ambiguous = Metadata {
            title: "AI时代".into(),
            ..Metadata::default()
        };
        let author_only = Metadata {
            authors: vec!["中文作者".into()],
            ..Metadata::default()
        };

        assert_eq!(ambiguous.writing_system(), WritingSystem::Unknown);
        assert_eq!(author_only.writing_system(), WritingSystem::Unknown);
    }
}

#[cfg(test)]
mod website_tests {
    use super::*;
    #[test]
    fn website_targets_are_separate_from_archive_resources() {
        for input in [
            "example.com/path?q=1#section",
            "www.example.com/path?q=1#section",
            "https://example.com/path?q=1#section",
        ] {
            let target = PublicationUrl::website(input).unwrap();
            assert!(target.website_url().unwrap().starts_with("https://"));
            assert!(target.website_url().unwrap().ends_with("/path?q=1#section"));
            assert_eq!(target.path(), "");
            assert!(target.resolve("file.xhtml").is_err());
        }
        for value in [
            "a@example.com",
            "3.14",
            "figure.png",
            "javascript:alert(1)",
            "mailto:a@example.com",
            "file:///tmp/a",
        ] {
            assert!(PublicationUrl::website(value).is_none(), "{value}");
        }
        assert!(PublicationUrl::parse("https://example.com").is_err());
    }
}

/// Display-session identity shared by a source block and its translated companion.
/// Source offsets are excluded because sentence splitting changes those ranges.
pub fn source_block_identity(source: &SourceRange) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut state = std::collections::hash_map::DefaultHasher::new();
    source.start.spine.hash(&mut state);
    source.start.node.hash(&mut state);
    state.finish()
}
