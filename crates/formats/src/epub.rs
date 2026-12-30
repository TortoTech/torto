//! Safe, pull-based EPUB publication parser.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::sync::Arc;

use crc32fast::hash as crc32;
use flate2::read::DeflateDecoder;
use quick_xml::Reader;
use quick_xml::events::Event;
use rebook_html::{
    SectionParseHints,
    parse_section_with_resource_metadata,
};
use rebook_publication::{
    Book, BookSource, Metadata, PublicationError, PublicationId, PublicationUrl, RenditionLayout,
    Resource, Section, SpineItem, SpineItemId, TocEntry,
};
use roxmltree::{Document, Node};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zip::{CompressionMethod, ZipArchive, ZipReadOptions};

use crate::source::{TocHeadingHint, collect_toc_heading_hints, promote_toc_headings};

use crate::continuations;
pub(crate) mod directory;
mod html_context;
mod navigation;
mod embedded;
mod presentation;
mod storage;
pub(super) use storage::Storage;
mod font_encryption;
mod metadata;
mod covers;
#[cfg(test)]
mod compatibility_tests;

/// Resource budgets applied before and during decompression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EpubLimits {
    /// Maximum compressed EPUB file size.
    archive_bytes: u64,
    /// Maximum number of non-directory archive entries.
    entries: usize,
    /// Maximum uncompressed size of one entry.
    entry_bytes: u64,
    /// Maximum declared uncompressed size across all entries.
    total_uncompressed_bytes: u64,
    /// Maximum uncompressed/compressed ratio for a non-empty entry.
    compression_ratio: u64,
    /// Maximum bytes accepted for one XML document.
    xml_bytes: u64,
    /// Maximum XML element nesting depth.
    xml_depth: usize,
}

impl Default for EpubLimits {
    fn default() -> Self {
        Self {
            archive_bytes: 512 * 1024 * 1024,
            entries: 10_000,
            entry_bytes: 64 * 1024 * 1024,
            total_uncompressed_bytes: 1024 * 1024 * 1024,
            compression_ratio: 200,
            xml_bytes: 8 * 1024 * 1024,
            xml_depth: 128,
        }
    }
}

/// Parser behavior for spec violations commonly found in real publications.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct EpubOpenOptions {
    /// Resource budgets.
    limits: EpubLimits,
    /// When true, missing or misplaced `mimetype` is an error instead of a warning.
    strict_container: bool,
}

/// Parsed EPUB backed by an open file or caller-provided bytes, with lazy resource reads.
#[derive(Debug)]
pub(super) struct EpubPublication {
    embedded: Arc<std::sync::Mutex<embedded::Images>>,
    navigation: rebook_publication::NavigationMetadata,
    cover_candidates: Vec<PublicationUrl>,
    font_decoders: HashMap<String, crate::font_data::Decoder>,
    toc_origin: rebook_publication::TableOfContentsOrigin,
    cover_page: Option<PublicationUrl>,
    book: Book,
    media_types: HashMap<String, String>,
    archive: EpubArchive,
    toc_heading_hints: HashMap<String, Vec<TocHeadingHint>>,
    html_context: crate::HtmlContext,
}

/// Descriptor-only state. It contains no decoded resources or parsed chapters.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ReadingIndex {
    pub book: Book,
    #[serde(default)]
    pub(super) navigation: rebook_publication::NavigationMetadata,
    #[serde(default)]
    toc_origin: rebook_publication::TableOfContentsOrigin,
    #[serde(default)]
    font_decoders: HashMap<String, crate::font_data::Decoder>,
    #[serde(default)]
    cover_candidates: Vec<PublicationUrl>,
    cover_page: Option<PublicationUrl>,
    media_types: HashMap<String, String>,
    navigation_documents: Vec<PublicationUrl>,
}

impl ReadingIndex {
    pub(super) fn is_svg(&self, href: &PublicationUrl) -> bool {
        self.media_types.get(href.path()).is_some_and(|t| t == "image/svg+xml")
    }
}

impl EpubPublication {
    fn is_svg(&self, href: &PublicationUrl) -> bool {
        self.media_types.get(href.path()).map_or_else(|| guess_media_type(href.path()) == "image/svg+xml", |t| t == "image/svg+xml")
    }
    pub(super) fn reading_index(&self) -> ReadingIndex {
        ReadingIndex {
            book: self.book.clone(),
            navigation: self.navigation.clone(),
            toc_origin: self.toc_origin,
            font_decoders: self.font_decoders.clone(),
            cover_candidates: self.cover_candidates.clone(),
            cover_page: self.cover_page.clone(),
            media_types: self.media_types.clone(),
            navigation_documents: self.html_context.navigation_documents.clone(),
        }
    }

    pub(super) fn from_reading_index(
        source: impl Into<Storage>,
        index: ReadingIndex,
    ) -> Result<Self, EpubError> {
        let limits = EpubLimits::default();
        let archive = EpubArchive::new(source.into(), limits)?;
        Ok(Self {
            embedded: Default::default(),
            navigation: index.navigation,
            cover_candidates: index.cover_candidates,
            font_decoders: index.font_decoders,
            toc_origin: index.toc_origin,
            toc_heading_hints: collect_toc_heading_hints(&index.book.table_of_contents),
            html_context: crate::HtmlContext::new(&index.book.table_of_contents, index.navigation_documents),
            book: index.book,
            cover_page: index.cover_page,
            media_types: index.media_types,
            archive,
        })
    }

    /// Opens an EPUB from immutable bytes using default limits.
    pub(super) fn open_bytes(bytes: impl Into<Arc<[u8]>>) -> Result<Self, EpubError> {
        Self::open_bytes_with_options(bytes, EpubOpenOptions::default())
    }

    /// Opens an EPUB from immutable bytes with explicit limits and compatibility behavior.
    fn open_bytes_with_options(
        bytes: impl Into<Arc<[u8]>>,
        options: EpubOpenOptions,
    ) -> Result<Self, EpubError> {
        Self::open_with_identity(Storage::Bytes(bytes.into()), options, None)
    }

    /// Converted publications may already have a source identity.
    pub(super) fn open_bytes_with_id(
        bytes: Arc<[u8]>,
        id: PublicationId,
    ) -> Result<Self, EpubError> {
        Self::open_with_identity(bytes.into(), EpubOpenOptions::default(), Some(id))
    }

    pub(super) fn open_storage(source: Storage) -> Result<Self, EpubError> {
        Self::open_with_identity(source, EpubOpenOptions::default(), None)
    }

    fn open_with_identity(
        source: Storage,
        options: EpubOpenOptions,
        id: Option<PublicationId>,
    ) -> Result<Self, EpubError> {
        let archive = EpubArchive::new(source, options.limits)?;
        validate_mimetype(&archive, options.strict_container)?;

        let (package_url, package) = archive.read_package()?;
        let mut package_model = parse_package(&package, &package_url)?;
        presentation::apply_legacy_options(&archive, &mut package_model);
        let font_decoders = font_encryption::read(&archive, &package);
        let cover_page = discover_cover_page(&archive, &package_model, &package, &package_url);
        let cover_candidates = covers::candidates(&archive, &package_model, &package, &package_url, cover_page.is_none());
        let cover = cover_candidates.first().cloned().or_else(|| package_model.cover.clone());

        let mut media_types = HashMap::new();
        for item in package_model
            .manifest_order
            .iter()
            .filter_map(|id| package_model.manifest.get(id))
        {
            media_types.insert(item.href.path().to_owned(), item.media_type.clone());
        }

        let mut reading_order = build_reading_order(&package_model, &archive)?;
        let (toc, toc_origin) = navigation::read(&archive, &package_model, &reading_order, &package_url);
        let navigation = navigation::auxiliary(&archive, &package_model, &package, &package_url);
        let table_of_contents = crate::source::publication_toc(toc, &package_model.metadata.title);
        navigation::add_nonspine_targets(&table_of_contents, &package_model, &archive, &mut reading_order);
        presentation::annotate(&mut reading_order, &package_model,
            navigation.page_progression == Some(rebook_publication::TextDirection::Rtl));
        let toc_heading_hints = collect_toc_heading_hints(&table_of_contents);
        let html_context =
            html_context::build(&package_model, &package, &package_url, &table_of_contents);
        html_context.mark_note_sections(&mut reading_order);
        if package_model.metadata.layout == RenditionLayout::Reflowable {
            continuations::mark_quote_continuations(
                &mut reading_order,
                &table_of_contents,
                |href| archive.read_content_xml(href).ok(),
            );
        }
        let id = match id {
            Some(id) => id,
            None => {
                let mut hash = Sha256::new();
                archive.source.scan(|chunk| hash.update(chunk))?;
                PublicationId::new(format!("{:x}", hash.finalize()))?
            }
        };

        Ok(Self {
            embedded: Default::default(),
            navigation,
            cover_candidates,
            font_decoders,
            toc_origin,
            cover_page,
            book: Book {
                id,
                metadata: package_model.metadata,
                cover,
                sections: reading_order,
                table_of_contents,
            },
            media_types,
            archive,
            toc_heading_hints,
            html_context,
        })
    }
}

#[cfg(test)]
use crate::html_context::collect_note_section_paths;

impl BookSource for EpubPublication {
    fn fixed_document(&self, index: usize) -> Result<Option<rebook_publication::FixedDocument>, PublicationError> {
        let Some(item) = self.book.sections.get(index).filter(|item| item.is_fixed_canvas()) else {
            return Ok(None);
        };
        if presentation::bitmap(&item.media_type) {
            return Ok(Some(rebook_publication::FixedDocument::Image(
                item.href.clone(),
            )));
        }
        if self.is_svg(&item.href) {
            return Ok(Some(rebook_publication::FixedDocument::Svg(item.href.clone())));
        }
        let mut canvas = None;
        self.section_with_canvas(index, false, Some(&mut canvas)).map_err(EpubError::into_publication_error)?;
        Ok(canvas)
    }

    fn image_resource_dimensions(
        &self,
        href: &PublicationUrl,
    ) -> Result<Option<[u32; 2]>, PublicationError> {
        if let Some(resource) = self.embedded_resource(href) {
            return Ok(crate::html_context::image_dimensions(&resource.bytes));
        }
        self.archive.image_dimensions(&href.resource_url())
            .map_err(EpubError::into_publication_error)
    }

    fn navigation_metadata(&self) -> Option<&rebook_publication::NavigationMetadata> { Some(&self.navigation) }
    fn raster_resource(&self, href: &PublicationUrl) -> Result<Option<rebook_publication::RasterResource>, PublicationError> {
        if self.is_svg(href) { crate::svg::raster(self, href) } else { Ok(None) }
    }
    fn raster_resource_dimensions(&self, href: &PublicationUrl) -> Result<Option<[u32; 2]>, PublicationError> {
        if self.is_svg(href) { self.html_context.svg_dimensions.get(self, href) } else { Ok(None) }
    }
    fn book(&self) -> &Book {
        &self.book
    }

    fn table_of_contents_origin(&self) -> rebook_publication::TableOfContentsOrigin {
        self.toc_origin
    }

    fn cover_candidates(&self) -> Vec<PublicationUrl> {
        self.cover_candidates.clone()
    }

    fn cover_section(&self) -> Result<Option<Section>, PublicationError> {
        let Some(href) = &self.cover_page else {
            return Ok(None);
        };
        if let Some(index) = self
            .book
            .sections
            .iter()
            .position(|s| s.href.path() == href.path())
        {
            return self.parse_section(index).map(Some);
        }
        let descriptor = SpineItem {
            id: SpineItemId::new("cover-page")?,
            href: href.clone(),
            media_type: "application/xhtml+xml".into(),
            linear: false,
            properties: Vec::new(),
        };
        let xml = self
            .archive
            .read_content_xml(href)
            .map_err(EpubError::into_publication_error)?;
        parse_section_with_resource_metadata(
            &xml,
            &descriptor,
            |href| self.archive.read_stylesheet(href).ok(),
            |_| false,
            |_| None,
            |href| self.font_traits(href),
            SectionParseHints::default(),
        )
        .map(Some)
        .map_err(|error| PublicationError::InvalidPublication(error.to_string()))
    }

    fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
        self.parse_section_ir(index, false)
            .map_err(EpubError::into_publication_error)
    }

    fn parse_section_without_body_margins(&self, index: usize) -> Result<Section, PublicationError> {
        self.parse_section_ir(index, true)
            .map_err(EpubError::into_publication_error)
    }

    fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
        let href = href.resource_url();
        if let Some(resource) = self.embedded_resource(&href) {
            return Ok(resource);
        }
        let bytes = self
            .resource_bytes(&href)
            .map_err(EpubError::into_publication_error)?;
        let media_type = self
            .media_types
            .get(href.path())
            .cloned()
            .unwrap_or_else(|| guess_media_type(href.path()).to_owned());
        Ok(Resource {
            href,
            media_type,
            bytes: bytes.into(),
        })
    }
}

impl EpubPublication {
    fn parse_section_ir(&self, index: usize, ignore_body_margins: bool) -> Result<Section, EpubError> {
        self.section_with_canvas(index,ignore_body_margins,None)
    }

    fn section_with_canvas(&self,index:usize,ignore_body_margins:bool,canvas:Option<&mut Option<rebook_publication::FixedDocument>>)->Result<Section,EpubError>{
        let descriptor = self.book.sections.get(index).ok_or_else(|| {
            EpubError::InvalidArchive(format!("section index out of bounds: {index}"))
        })?;
        let xml = match descriptor.media_type.as_str() {
            "application/xhtml+xml" | "text/html" => self.archive.read_content_xml(&descriptor.href)?,
            mime if mime == "image/svg+xml" || presentation::bitmap(mime) => "<html><body><img src=\"#\"/></body></html>".into(),
            _ => return Err(EpubError::Unsupported(format!("reflowable section media type: {}", descriptor.media_type))),
        };
        let linked_document = |href: &PublicationUrl| {
            let mime = self.media_types.get(href.path())?;
            matches!(mime.as_str(), "application/xhtml+xml" | "text/html")
                .then(|| self.archive.read_content_xml(&href.resource_url()).ok())
                .flatten()
        };
        let mut section = rebook_html::parse_section_with_canvas(
            &xml,
            descriptor,
            |href| self.archive.read_stylesheet(href).ok(),
            |href| self.is_decorative_separator_image(href),
            |href| self.archive.image_dimensions(href).ok().flatten(),
            |href| self.font_traits(href),
            SectionParseHints {
                embedded: Some(&self.image_resolver(index)),
                ignore_body_margins,
                linked_footnote_document: Some(&linked_document),
                ..self.html_context.hints(descriptor)
            },canvas,
        )?;
        self.html_context.mark_note_references(&mut section);
        if !descriptor.is_fixed_canvas()
            && let Some(hints) = self.toc_heading_hints.get(descriptor.href.path())
        {
            promote_toc_headings(&mut section, hints);
        }
        Ok(section)
    }

    fn is_decorative_separator_image(&self, href: &PublicationUrl) -> bool {
        self.html_context
            .is_separator_size(href, || self.archive.image_dimensions(href).ok().flatten())
    }

    fn font_traits(&self, href: &PublicationUrl) -> Option<rebook_html::FontTraits> {
        self.html_context.font_traits(href, || {
            (self.archive.entries.get(href.path())?.size <= crate::font_metadata::MAX_FONT_BYTES as u64)
                .then(|| self.resource_bytes(href).ok()).flatten()
        })
    }

    fn resource_bytes(&self, href: &PublicationUrl) -> Result<Vec<u8>, EpubError> {
        let mut bytes = self.archive.read(href)?;
        if let Some(decoder) = self.font_decoders.get(href.path()) {
            ensure_limit(bytes.len() <= crate::font_metadata::MAX_FONT_BYTES, "embedded font exceeds byte limit")?;
            decoder.apply(&mut bytes);
        }
        Ok(bytes)
    }
}

#[derive(Debug)]
struct EpubArchive {
    source: Storage,
    entries: HashMap<String, ArchiveEntry>,
    limits: EpubLimits,
}

#[derive(Debug, Clone)]
struct ArchiveEntry {
    data_start: u64,
    size: u64,
    compressed_size: u64,
    stored: bool,
    crc32: u32,
    ordinal: usize,
}

#[derive(Debug, Clone)]
struct CentralDirectoryEntry {
    compressed_size: u64,
    size: u64,
    crc32: u32,
    method: u16,
    encrypted: bool,
    symbolic_link: bool,
    data_descriptor: bool,
    modified: u32,
    unicode_path: Option<Vec<u8>>,
}

const ZIP_SIGNATURE_SIZE: usize = 4;
const ZIP_LOCAL_HEADER_SIZE: usize = 30;
const ZIP_CENTRAL_HEADER_SIZE: usize = 46;
const ZIP_EOCD_SIZE: usize = 22;
const ZIP_MAX_COMMENT_SIZE: usize = u16::MAX as usize;
const ZIP_LOCAL_HEADER_SIGNATURE: [u8; ZIP_SIGNATURE_SIZE] = [0x50, 0x4b, 0x03, 0x04];
const ZIP_CENTRAL_HEADER_SIGNATURE: [u8; ZIP_SIGNATURE_SIZE] = [0x50, 0x4b, 0x01, 0x02];
const ZIP_EOCD_SIGNATURE: [u8; ZIP_SIGNATURE_SIZE] = [0x50, 0x4b, 0x05, 0x06];
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_METHOD_DEFLATED: u16 = 8;

struct LocalHeader<'a> {
    name_bytes: &'a [u8],
    extra: &'a [u8],
    data_start: usize,
    compressed_size: u64,
    size: u64,
    crc32: u32,
    method: u16,
    encrypted: bool,
    data_descriptor: bool,
    modified: u32,
}

impl EpubArchive {
    fn new(source: Storage, limits: EpubLimits) -> Result<Self, EpubError> {
        ensure_limit(source.len() <= limits.archive_bytes, "archive exceeds configured byte limit")?;
        source.check()?;
        let entries = match Self::from_zip_archive(&source, limits) {
            Ok(entries) => entries,
            Err(EpubError::Zip(_)) => {
                Self::from_local_headers(&source.recovery_bytes()?, limits)?
            }
            Err(error) => return Err(error),
        };
        source.check()?;
        Ok(Self { source, entries, limits })
    }

    fn from_zip_archive(
        source: &Storage,
        limits: EpubLimits,
    ) -> Result<HashMap<String, ArchiveEntry>, EpubError> {
        let mut archive = ZipArchive::new(std::io::BufReader::new(source.reader(0)))?;
        ensure_limit(
            archive.len() <= limits.entries,
            format!(
                "archive contains {} entries; limit is {}",
                archive.len(),
                limits.entries
            ),
        )?;

        let mut entries = HashMap::with_capacity(archive.len());
        let mut total_uncompressed = 0_u64;
        for index in 0..archive.len() {
            // Unreadable entry offsets may still be recovered from local headers.
            // Once an entry is readable, conflicting metadata is a hard failure
            // and must not be downgraded to the recovery path by `new`.
            archive.by_index(index)?;
            let file = archive
                .by_index_with_options(
                    index,
                    ZipReadOptions::new().enforce_header_consistency(true),
                )
                .map_err(|error| EpubError::InvalidArchive(error.to_string()))?;
            if file.is_dir() {
                continue;
            }
            if file.encrypted() {
                return Err(EpubError::Unsupported(
                    "encrypted ZIP entries are not supported".into(),
                ));
            }
            let entry_name = file.name()?;
            if file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170_000 == 0o120_000)
            {
                return Err(EpubError::InvalidArchive(format!(
                    "symbolic-link ZIP entry is not allowed: {entry_name}"
                )));
            }

            let href = PublicationUrl::from_archive_path(&entry_name)?.resource_url();
            ensure_limit(
                file.size() <= limits.entry_bytes,
                format!(
                    "entry {} declares {} uncompressed bytes; per-entry limit is {}",
                    href,
                    file.size(),
                    limits.entry_bytes
                ),
            )?;
            ensure_compression_ratio(file.size(), file.compressed_size(), limits, &href)?;
            total_uncompressed = total_uncompressed
                .checked_add(file.size())
                .ok_or_else(|| EpubError::ResourceLimit("uncompressed size overflow".into()))?;
            ensure_limit(
                total_uncompressed <= limits.total_uncompressed_bytes,
                format!(
                    "archive declares {total_uncompressed} uncompressed bytes; total limit is {}",
                    limits.total_uncompressed_bytes
                ),
            )?;

            // Keep the payload range only after validating the local header
            // against the directory. Do not reopen the ZIP for every resource.
            if !matches!(file.compression(), CompressionMethod::Stored | CompressionMethod::Deflated) {
                return Err(EpubError::Unsupported(format!("unsupported compression for {href}")));
            }
            let data_start = file.data_start().ok_or_else(|| {
                EpubError::InvalidArchive(format!("missing payload offset for {href}"))
            })?;
            if data_start.checked_add(file.compressed_size()).is_none_or(|end| end > source.len()) {
                return Err(EpubError::InvalidArchive(format!("invalid payload range for {href}")));
            }
            let entry = ArchiveEntry {
                data_start,
                size: file.size(),
                compressed_size: file.compressed_size(),
                stored: file.compression() == CompressionMethod::Stored,
                crc32: file.crc32(),
                ordinal: index,
            };
            if entries.insert(href.path().to_owned(), entry).is_some() {
                return Err(EpubError::InvalidArchive(format!(
                    "duplicate canonical ZIP entry: {href}"
                )));
            }
        }
        Ok(entries)
    }

    fn from_local_headers(
        bytes: &[u8],
        limits: EpubLimits,
    ) -> Result<HashMap<String, ArchiveEntry>, EpubError> {
        let central_entries = parse_central_directory(bytes)?;
        let mut entries = HashMap::new();
        let mut total_uncompressed = 0_u64;
        let mut physical_entry_count = 0_usize;
        let mut scan_start = 0_usize;

        while scan_start + ZIP_LOCAL_HEADER_SIZE <= bytes.len() {
            let Some(relative_offset) =
                bytes[scan_start..]
                    .windows(ZIP_SIGNATURE_SIZE)
                    .position(|window| {
                        window == ZIP_LOCAL_HEADER_SIGNATURE
                            || window == ZIP_CENTRAL_HEADER_SIGNATURE
                            || window == ZIP_EOCD_SIGNATURE
                    })
            else {
                break;
            };
            let header_offset = scan_start + relative_offset;
            // Archive comments may contain arbitrary bytes, including ZIP files.
            if bytes[header_offset..header_offset + ZIP_SIGNATURE_SIZE]
                != ZIP_LOCAL_HEADER_SIGNATURE
            {
                break;
            }
            scan_start = header_offset.saturating_add(ZIP_SIGNATURE_SIZE);
            let Some((path, recovered)) = recover_local_entry(
                bytes,
                header_offset,
                &central_entries,
                limits,
                physical_entry_count,
            )?
            else {
                continue;
            };
            total_uncompressed = total_uncompressed
                .checked_add(recovered.size)
                .ok_or_else(|| EpubError::ResourceLimit("uncompressed size overflow".into()))?;
            ensure_limit(
                total_uncompressed <= limits.total_uncompressed_bytes,
                format!(
                    "archive declares {total_uncompressed} uncompressed bytes; total limit is {}",
                    limits.total_uncompressed_bytes
                ),
            )?;
            physical_entry_count = physical_entry_count.saturating_add(1);
            ensure_limit(
                physical_entry_count <= limits.entries,
                format!(
                    "archive contains more than {} recoverable entries",
                    limits.entries
                ),
            )?;
            // The recovery parser already checked this range against the slice.
            // Never interpret signatures inside its compressed payload as entries.
            scan_start = (recovered.data_start + recovered.compressed_size) as usize;
            if entries.insert(path.clone(), recovered).is_some() {
                return Err(EpubError::InvalidArchive(format!(
                    "duplicate canonical ZIP entry: {path}"
                )));
            }
        }

        if entries.is_empty() {
            return Err(EpubError::InvalidArchive(
                "archive has no recoverable local file headers".into(),
            ));
        }
        if !central_entries.is_empty()
            && entries.len()
                != central_entries
                    .keys()
                    .filter(|name| !name.ends_with('/'))
                    .count()
        {
            return Err(EpubError::InvalidArchive(
                "central directory contains entries without matching local headers".into(),
            ));
        }
        Ok(entries)
    }

    fn entry_reader<'a>(
        &'a self,
        href: &PublicationUrl,
    ) -> Result<(&'a ArchiveEntry, Box<dyn Read + 'a>), EpubError> {
        let entry = self
            .entries
            .get(href.path())
            .ok_or_else(|| EpubError::ResourceNotFound(href.to_string()))?;
        ensure_limit(
            entry.size <= self.limits.entry_bytes,
            format!("resource exceeded size budget: {href}"),
        )?;
        ensure_compression_ratio(entry.size, entry.compressed_size, self.limits, href)?;

        self.source.check()?;
        let compressed = self.source.reader(entry.data_start).take(entry.compressed_size);
        let stream: Box<dyn Read + '_> = if entry.stored {
            Box::new(compressed)
        } else {
            Box::new(DeflateDecoder::new(compressed))
        };
        Ok((entry, stream))
    }

    fn image_dimensions(&self, href: &PublicationUrl) -> Result<Option<[u32; 2]>, EpubError> {
        let (entry, mut reader) = self.entry_reader(href)?;
        let mut prefix = Vec::new();
        if let Some(size) = probe_image_header(&mut reader, entry.size, &mut prefix)? {
            // This is a geometry hint only. Actual image reads still validate
            // the entire entry and its CRC before any pixels are published.
            return Ok(Some(size));
        }
        // Small files and unusual or very long headers follow the checked
        // path. Continue the same inflater rather than reading the prefix twice.
        let mut full = Cursor::new(prefix).chain(reader);
        let bytes = self.read_checked(href, entry, &mut full)?;
        Ok(crate::html_context::decode_dimensions(&bytes))
    }

    fn read(&self, href: &PublicationUrl) -> Result<Vec<u8>, EpubError> {
        let (entry, mut reader) = self.entry_reader(href)?;
        self.read_checked(href, entry, &mut reader)
    }

    fn read_checked(
        &self,
        href: &PublicationUrl,
        entry: &ArchiveEntry,
        reader: &mut impl Read,
    ) -> Result<Vec<u8>, EpubError> {
        let bytes = read_bounded(reader, entry.size, self.limits.entry_bytes, href)?;
        ensure_limit(
            u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= self.limits.entry_bytes,
            format!("resource expanded beyond size budget: {href}"),
        )?;
        ensure_limit(
            u64::try_from(bytes.len()).unwrap_or(u64::MAX) == entry.size,
            format!(
                "resource size disagrees with ZIP metadata for {href}: expected {}, decoded {}",
                entry.size,
                bytes.len()
            ),
        )?;
        if crc32(&bytes) != entry.crc32 {
            return Err(EpubError::InvalidArchive(format!(
                "resource CRC32 check failed: {href}"
            )));
        }
        Ok(bytes)
    }

    fn read_package(&self) -> Result<(PublicationUrl, String), EpubError> {
        let container_url = PublicationUrl::parse("META-INF/container.xml")?;
        let container = self.read_xml(&container_url)?;
        let rootfile_path = parse_container(&container)?;
        let package_url = PublicationUrl::from_archive_path(&rootfile_path)?.resource_url();
        let package = self.read_xml(&package_url)?;
        Ok((package_url, package))
    }

    fn read_xml(&self, href: &PublicationUrl) -> Result<String, EpubError> {
        self.read_xml_document(href, false)
    }

    fn read_content_xml(&self, href: &PublicationUrl) -> Result<String, EpubError> {
        self.read_xml_document(href, true)
    }

    fn read_xml_document(
        &self,
        href: &PublicationUrl,
        recover_content: bool,
    ) -> Result<String, EpubError> {
        let entry = self
            .entries
            .get(href.path())
            .ok_or_else(|| EpubError::ResourceNotFound(href.to_string()))?;
        ensure_limit(
            entry.size <= self.limits.xml_bytes,
            format!(
                "XML resource {} declares {} bytes; XML limit is {}",
                href, entry.size, self.limits.xml_bytes
            ),
        )?;
        let bytes = self.read(href)?;
        let text = decode_xml(&bytes, href)?;
        if recover_content {
            return crate::markup::html(
                &text,
                crate::markup::Limits {
                    bytes: usize::try_from(self.limits.xml_bytes).unwrap_or(usize::MAX),
                    depth: self.limits.xml_depth,
                    ..Default::default()
                },
            )
            .map(Cow::into_owned)
            .map_err(|message| EpubError::InvalidXml {
                resource: href.to_string(),
                message,
            });
        }
        sanitize_and_validate_xml(&text, href, self.limits.xml_depth)
    }

    fn read_stylesheet(&self, href: &PublicationUrl) -> Result<String, EpubError> {
        let entry = self
            .entries
            .get(href.path())
            .ok_or_else(|| EpubError::ResourceNotFound(href.to_string()))?;
        ensure_limit(
            entry.size <= self.limits.xml_bytes,
            format!(
                "stylesheet {} declares {} bytes; text limit is {}",
                href, entry.size, self.limits.xml_bytes
            ),
        )?;
        decode_xml(&self.read(href)?, href)
    }
}

fn recover_local_entry(
    bytes: &[u8],
    header_offset: usize,
    central_entries: &HashMap<String, CentralDirectoryEntry>,
    limits: EpubLimits,
    ordinal: usize,
) -> Result<Option<(String, ArchiveEntry)>, EpubError> {
    let Some(header) = parse_local_header(bytes, header_offset) else {
        return Ok(None);
    };
    let Some(file_name) = decode_zip_name(header.name_bytes) else {
        return Ok(None);
    };
    let central = central_entries.get(&file_name);
    if file_name.ends_with('/') {
        return Ok(None);
    }
    if !central_entries.is_empty() && central.is_none() {
        return Err(EpubError::InvalidArchive(format!(
            "local ZIP filename is absent from central directory: {file_name}"
        )));
    }
    if header.encrypted || central.is_some_and(|entry| entry.encrypted) {
        return Err(EpubError::Unsupported(
            "encrypted ZIP entries are not supported".into(),
        ));
    }
    if central.is_some_and(|entry| entry.symbolic_link) {
        return Err(EpubError::InvalidArchive(format!(
            "symbolic-link ZIP entry is not allowed: {file_name}"
        )));
    }
    if let Some(central) = central {
        let data_matches =
            |local, expected| local == expected || header.data_descriptor && local == 0;
        if header.data_descriptor != central.data_descriptor
            || header.modified != central.modified
            || zip_unicode_path(header.extra)? != central.unicode_path
            || !data_matches(u64::from(header.crc32), u64::from(central.crc32))
            || !data_matches(header.compressed_size, central.compressed_size)
            || !data_matches(header.size, central.size)
        {
            return Err(EpubError::InvalidArchive(format!(
                "ZIP metadata disagrees between headers: {file_name}"
            )));
        }
    }

    let method = central.map_or(header.method, |entry| entry.method);
    if method != header.method {
        return Err(EpubError::InvalidArchive(format!(
            "ZIP compression method disagrees between headers: {file_name}"
        )));
    }
    if method != ZIP_METHOD_STORED && method != ZIP_METHOD_DEFLATED {
        return Err(EpubError::Unsupported(format!(
            "ZIP compression method {method} is not supported"
        )));
    }
    let compressed_size = central
        .map_or(header.compressed_size, |entry| entry.compressed_size)
        .max(header.compressed_size);
    let size = central
        .map_or(header.size, |entry| entry.size)
        .max(header.size);
    let data_end = header
        .data_start
        .checked_add(usize::try_from(compressed_size).unwrap_or(usize::MAX));
    if data_end.is_none_or(|end| end > bytes.len()) {
        return Ok(None);
    }

    let href = PublicationUrl::from_archive_path(&file_name)?.resource_url();
    ensure_limit(
        size <= limits.entry_bytes,
        format!(
            "entry {href} declares {size} uncompressed bytes; per-entry limit is {}",
            limits.entry_bytes
        ),
    )?;
    ensure_compression_ratio(size, compressed_size, limits, &href)?;
    Ok(Some((
        href.path().to_owned(),
        ArchiveEntry {
            data_start: header.data_start as u64,
            size,
            compressed_size,
            stored: method == ZIP_METHOD_STORED,
            crc32: central.map_or(header.crc32, |entry| entry.crc32),
            ordinal,
        },
    )))
}

fn parse_local_header(bytes: &[u8], offset: usize) -> Option<LocalHeader<'_>> {
    let header = bytes.get(offset..offset.checked_add(ZIP_LOCAL_HEADER_SIZE)?)?;
    if header.get(..ZIP_SIGNATURE_SIZE)? != ZIP_LOCAL_HEADER_SIGNATURE {
        return None;
    }
    let flags = read_u16(header, 6)?;
    let method = read_u16(header, 8)?;
    let crc32 = read_u32(header, 14)?;
    let compressed_size = u64::from(read_u32(header, 18)?);
    let size = u64::from(read_u32(header, 22)?);
    let name_length = usize::from(read_u16(header, 26)?);
    let extra_length = usize::from(read_u16(header, 28)?);
    if name_length == 0 || name_length > 1024 {
        return None;
    }
    let name_start = offset.checked_add(ZIP_LOCAL_HEADER_SIZE)?;
    let name_end = name_start.checked_add(name_length)?;
    let data_start = name_end.checked_add(extra_length)?;
    Some(LocalHeader {
        name_bytes: bytes.get(name_start..name_end)?,
        extra: bytes.get(name_end..data_start)?,
        data_start,
        compressed_size,
        size,
        crc32,
        method,
        encrypted: flags & 1 != 0,
        data_descriptor: flags & 8 != 0,
        modified: read_u32(header, 10)?,
    })
}

fn parse_central_directory(
    bytes: &[u8],
) -> Result<HashMap<String, CentralDirectoryEntry>, EpubError> {
    let search_start = bytes
        .len()
        .saturating_sub(ZIP_EOCD_SIZE + ZIP_MAX_COMMENT_SIZE);
    // A comment can itself contain a ZIP/EOCD signature. Keep looking until a
    // candidate describes an actual central directory in this outer archive.
    for (relative, magic) in bytes[search_start..]
        .windows(ZIP_SIGNATURE_SIZE)
        .enumerate()
        .rev()
    {
        if magic != ZIP_EOCD_SIGNATURE {
            continue;
        }
        let offset = search_start + relative;
        let Some(comment_size) = read_u16(bytes, offset + 20).map(usize::from) else {
            continue;
        };
        if offset + ZIP_EOCD_SIZE + comment_size != bytes.len() {
            continue;
        }
        if let Some(entries) = parse_central_directory_at(bytes, offset)?
            && !entries.is_empty()
        {
            return Ok(entries);
        }
    }
    Ok(HashMap::new())
}

fn parse_central_directory_at(
    bytes: &[u8],
    eocd_offset: usize,
) -> Result<Option<HashMap<String, CentralDirectoryEntry>>, EpubError> {
    let Some(eocd) = bytes.get(eocd_offset..eocd_offset.saturating_add(ZIP_EOCD_SIZE)) else {
        return Ok(None);
    };
    if read_u16(eocd, 4) != Some(0) || read_u16(eocd, 6) != Some(0) {
        return Ok(None);
    }
    let Some(entry_count) = read_u16(eocd, 10).map(usize::from) else {
        return Ok(None);
    };
    let Some(directory_size) = read_u32(eocd, 12).and_then(|value| usize::try_from(value).ok())
    else {
        return Ok(None);
    };
    let Some(mut position) = read_u32(eocd, 16).and_then(|value| usize::try_from(value).ok())
    else {
        return Ok(None);
    };
    if position
        .checked_add(directory_size)
        .is_none_or(|end| end > eocd_offset)
    {
        return Ok(None);
    }

    let mut entries = HashMap::with_capacity(entry_count);
    for _ in 0..entry_count {
        let Some(header) = bytes.get(position..position.saturating_add(ZIP_CENTRAL_HEADER_SIZE))
        else {
            return Ok(None);
        };
        if header.get(..ZIP_SIGNATURE_SIZE) != Some(ZIP_CENTRAL_HEADER_SIGNATURE.as_slice()) {
            return Ok(None);
        }
        let Some(name_length) = read_u16(header, 28).map(usize::from) else {
            return Ok(None);
        };
        let Some(extra_length) = read_u16(header, 30).map(usize::from) else {
            return Ok(None);
        };
        let Some(comment_length) = read_u16(header, 32).map(usize::from) else {
            return Ok(None);
        };
        let Some(name_start) = position.checked_add(ZIP_CENTRAL_HEADER_SIZE) else {
            return Ok(None);
        };
        let Some(name_end) = name_start.checked_add(name_length) else {
            return Ok(None);
        };
        let Some(entry_end) = name_end
            .checked_add(extra_length)
            .and_then(|value| value.checked_add(comment_length))
        else {
            return Ok(None);
        };
        let Some(name_bytes) = bytes.get(name_start..name_end) else {
            return Ok(None);
        };
        let name = decode_zip_name(name_bytes).ok_or_else(|| {
            EpubError::InvalidArchive("invalid central directory filename".into())
        })?;
        let flags = read_u16(header, 8).unwrap_or_default();
        let external_attributes = read_u32(header, 38).unwrap_or_default();
        let host_system = header.get(5).copied().unwrap_or_default();
        let unix_mode = external_attributes >> 16;
        if entries
            .insert(
                name.clone(),
                CentralDirectoryEntry {
                    compressed_size: u64::from(read_u32(header, 20).unwrap_or_default()),
                    size: u64::from(read_u32(header, 24).unwrap_or_default()),
                    crc32: read_u32(header, 16).unwrap_or_default(),
                    method: read_u16(header, 10).unwrap_or_default(),
                    encrypted: flags & 1 != 0,
                    symbolic_link: host_system == 3 && unix_mode & 0o170_000 == 0o120_000,
                    data_descriptor: flags & 8 != 0,
                    modified: read_u32(header, 12).unwrap_or_default(),
                    unicode_path: zip_unicode_path(
                        bytes
                            .get(name_end..name_end + extra_length)
                            .ok_or_else(|| {
                                EpubError::InvalidArchive("truncated ZIP extra fields".into())
                            })?,
                    )?,
                },
            )
            .is_some()
        {
            return Err(EpubError::InvalidArchive(format!(
                "duplicate ZIP filename: {name}"
            )));
        }
        position = entry_end;
    }
    Ok(Some(entries))
}

// Info-ZIP Unicode Path can override the raw filename in another ZIP reader.
// Recovery must check it too, rather than accepting a second interpretation.
fn zip_unicode_path(mut extra: &[u8]) -> Result<Option<Vec<u8>>, EpubError> {
    let mut path = None;
    while !extra.is_empty() {
        let tag = read_u16(extra, 0);
        let size = read_u16(extra, 2).map(usize::from);
        let Some((tag, size)) = tag.zip(size) else {
            return Err(EpubError::InvalidArchive(
                "truncated ZIP extra field".into(),
            ));
        };
        let Some(value) = extra.get(4..4 + size) else {
            return Err(EpubError::InvalidArchive(
                "truncated ZIP extra field".into(),
            ));
        };
        if tag == 0x7075 {
            path = Some(value.to_vec());
        }
        extra = &extra[4 + size..];
    }
    Ok(path)
}

fn decode_zip_name(bytes: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(bytes).ok()?;
    (!name.contains('\0')).then(|| name.to_owned())
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let value: [u8; 2] = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(value))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let value: [u8; 4] = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(value))
}

/// Some codecs expect a seekable file or buffer all of their input. Feed
/// them a growing, bounded prefix rather than the full uncompressed resource.
fn probe_image_header(
    reader: &mut impl Read,
    size: u64,
    prefix: &mut Vec<u8>,
) -> std::io::Result<Option<[u32; 2]>> {
    for end in crate::html_context::HEADER_STEPS {
        if size <= end as u64 {
            break;
        }
        let start = prefix.len();
        prefix.resize(end, 0);
        reader.read_exact(&mut prefix[start..])?;
        if let Some(dimensions) = crate::html_context::decode_dimensions(prefix) {
            return Ok(Some(dimensions));
        }
    }
    Ok(None)
}

fn read_bounded(
    reader: &mut impl Read,
    expected_size: u64,
    limit: u64,
    href: &PublicationUrl,
) -> Result<Vec<u8>, EpubError> {
    let capacity = usize::try_from(expected_size).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    ensure_limit(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= limit,
        format!("resource expanded beyond size budget: {href}"),
    )?;
    Ok(bytes)
}

fn discover_cover_page(
    archive: &EpubArchive,
    package: &PackageModel,
    xml: &str,
    package_url: &PublicationUrl,
) -> Option<PublicationUrl> {
    let mut candidates = Vec::new();
    if let Ok(document) = Document::parse(xml) {
        for node in document.descendants().filter(Node::is_element) {
            if node.tag_name().name() == "reference"
                && token_attribute(node, "type")
                    .iter()
                    .any(|token| token == "cover")
                && let Some(href) = attribute_local(node, "href")
                && let Ok(href) = package_url.resolve(href)
            {
                candidates.push((href.resource_url(), true));
            }
        }
    }
    if let Some(nav) = package
        .manifest
        .values()
        .find(|item| item.properties.iter().any(|p| p == "nav"))
        && let Ok(xml) = archive.read_content_xml(&nav.href)
        && let Ok(document) = Document::parse(&xml)
    {
        for node in document.descendants().filter(Node::is_element) {
            if node.tag_name().name() == "a"
                && token_attribute(node, "type")
                    .iter()
                    .any(|token| token == "cover")
                && let Some(href) = attribute_local(node, "href")
                && let Ok(href) = nav.href.resolve(href)
            {
                candidates.push((href.resource_url(), true));
            }
        }
    }
    // Bound discovery to the front matter; never scan all chapters for a thumbnail.
    for spine in package.spine.iter().take(3) {
        if let Some(item) = package.manifest.get(&spine.idref)
            && matches!(
                item.media_type.as_str(),
                "application/xhtml+xml" | "text/html"
            )
        {
            candidates.push((item.href.clone(), false));
        }
    }
    candidates.into_iter().find_map(|(href, explicit)| {
        let xml = archive.read_content_xml(&href).ok()?;
        let document = Document::parse(&xml).ok()?;
        let marked_cover = document.descendants().filter(Node::is_element).any(|node| {
            token_attribute(node, "type")
                .iter()
                .any(|token| token == "cover")
        });
        (explicit || marked_cover).then_some(href)
    })
}

#[derive(Debug)]
struct PackageModel {
    explicit_layout: bool,
    spread: Option<String>,
    open_to_spread: Option<bool>,
    metadata: Metadata,
    cover: Option<PublicationUrl>,
    manifest: BTreeMap<String, ManifestItem>,
    manifest_order: Vec<String>,
    spine: Vec<SpineReference>,
    ncx_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ManifestItem {
    id: String,
    href: PublicationUrl,
    media_type: String,
    properties: Vec<String>,
    fallback: Option<String>,
}

#[derive(Debug)]
struct SpineReference {
    idref: String,
    linear: bool,
    properties: Vec<String>,
}

fn validate_mimetype(archive: &EpubArchive, strict: bool) -> Result<(), EpubError> {
    let href = PublicationUrl::parse("mimetype")?;
    let Some(entry) = archive.entries.get(href.path()) else {
        return container_issue(strict, "EPUB archive is missing its root mimetype entry");
    };
    let bytes = archive.read(&href)?;
    let valid_value = bytes == b"application/epub+zip";
    if !valid_value || !entry.stored || entry.ordinal != 0 {
        return container_issue(
            strict,
            "mimetype must be the first, stored entry and contain application/epub+zip",
        );
    }
    Ok(())
}

fn container_issue(strict: bool, message: &str) -> Result<(), EpubError> {
    if strict {
        Err(EpubError::InvalidArchive(message.into()))
    } else {
        Ok(())
    }
}

fn parse_container(xml: &str) -> Result<String, EpubError> {
    let document = Document::parse(xml)?;
    document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "rootfile")
        .and_then(|node| attribute_local(node, "full-path"))
        .map(str::to_owned)
        .ok_or_else(|| EpubError::InvalidXml {
            resource: "META-INF/container.xml".into(),
            message: "container has no rootfile full-path".into(),
        })
}

fn parse_package_metadata(package: Node<'_, '_>) -> (Metadata, Option<String>) {
    let metadata_node = package
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == "metadata");
    let title = metadata_node
        .and_then(|metadata| first_descendant_text(metadata, "title"))
        .unwrap_or_else(|| "Untitled publication".into());
    let (authors, details) = metadata::details(metadata_node);
    let languages =
        metadata_node.map_or_else(Vec::new, |metadata| descendant_texts(metadata, "language"));
    let layout = metadata_node
        .and_then(|metadata| {
            metadata.descendants().find(|node| {
                node.is_element()
                    && node.tag_name().name() == "meta"
                    && attribute_local(*node, "property") == Some("rendition:layout")
            })
        })
        .and_then(normalized_node_text)
        .filter(|value| value == "pre-paginated")
        .map_or(RenditionLayout::Reflowable, |_| {
            RenditionLayout::PrePaginated
        });
    let epub2_cover_id = metadata_node.and_then(|metadata| {
        metadata
            .descendants()
            .find(|node| {
                node.is_element()
                    && node.tag_name().name() == "meta"
                    && attribute_local(*node, "name") == Some("cover")
            })
            .and_then(|node| attribute_local(node, "content"))
            .map(str::to_owned)
    });
    (
        Metadata {
            title,
            authors,
            languages,
            layout,
            details,
        },
        epub2_cover_id,
    )
}

pub(super) fn metadata_only(source: Storage) -> Result<Metadata, EpubError> {
    let options = EpubOpenOptions::default();
    let archive = EpubArchive::new(source, options.limits)?;
    validate_mimetype(&archive, options.strict_container)?;
    let (url, xml) = archive.read_package()?;
    let document = Document::parse(&xml)?;
    Ok(parse_package_metadata(package_node(&document, &url)?).0)
}

fn package_node<'a>(document: &'a Document<'_>, package_url: &PublicationUrl) -> Result<Node<'a, 'a>, EpubError> {
    document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "package")
        .ok_or_else(|| EpubError::InvalidXml {
            resource: package_url.to_string(),
            message: "package document has no package element".into(),
        })
}

fn parse_package(xml: &str, package_url: &PublicationUrl) -> Result<PackageModel, EpubError> {
    let document = Document::parse(xml)?;
    let package = package_node(&document, package_url)?;
    let (metadata, epub2_cover_id) = parse_package_metadata(package);

    let manifest_node = package
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == "manifest")
        .ok_or_else(|| EpubError::InvalidXml {
            resource: package_url.to_string(),
            message: "package document has no manifest".into(),
        })?;
    let mut manifest = BTreeMap::new();
    let mut manifest_order = Vec::new();
    for item in manifest_node
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "item")
    {
        let id = required_attribute(item, "id", package_url)?;
        let raw_href = required_attribute(item, "href", package_url)?;
        let media_type = required_attribute(item, "media-type", package_url)?
            .split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        let href = package_url.resolve(&raw_href)?.resource_url();
        let properties = token_attribute(item, "properties");
        let model = ManifestItem {
            id: id.clone(),
            href,
            media_type,
            properties,
            fallback: attribute_local(item, "fallback").map(str::to_owned),
        };
        if manifest.insert(id.clone(), model).is_some() {
            return Err(EpubError::InvalidXml {
                resource: package_url.to_string(),
                message: format!("duplicate manifest ID: {id}"),
            });
        }
        manifest_order.push(id);
    }
    let cover = manifest_order
        .iter()
        .filter_map(|id| manifest.get(id))
        .find(|item| {
            item.properties
                .iter()
                .any(|property| property == "cover-image")
        })
        .or_else(|| {
            epub2_cover_id
                .as_ref()
                .and_then(|cover_id| manifest.get(cover_id))
        })
        .map(|item| item.href.clone());

    let spine_node = package
        .children()
        .find(|node| node.is_element() && node.tag_name().name() == "spine")
        .ok_or_else(|| EpubError::InvalidXml {
            resource: package_url.to_string(),
            message: "package document has no spine".into(),
        })?;
    let ncx_id = attribute_local(spine_node, "toc").map(str::to_owned);
    let mut spine = Vec::new();
    for itemref in spine_node
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "itemref")
    {
        spine.push(SpineReference {
            idref: required_attribute(itemref, "idref", package_url)?,
            linear: attribute_local(itemref, "linear") != Some("no"),
            properties: token_attribute(itemref, "properties"),
        });
    }
    if spine.is_empty() {
        return Err(EpubError::InvalidXml {
            resource: package_url.to_string(),
            message: "package spine is empty".into(),
        });
    }

    let rendition = |key: &str| {
        package
            .children()
            .find(|n| n.has_tag_name("metadata"))
            .and_then(|m| {
                m.children().find(|n| {
                    n.has_tag_name("meta")
                        && n.attribute("property") == Some(key)
                        && !n.has_attribute("refines")
                })
            })
            .and_then(normalized_node_text)
    };
    Ok(PackageModel {
        explicit_layout: rendition("rendition:layout").is_some(),
        spread: rendition("rendition:spread"),
        open_to_spread: None,
        metadata,
        cover,
        manifest,
        manifest_order,
        spine,
        ncx_id,
    })
}

fn build_reading_order(package: &PackageModel, archive: &EpubArchive) -> Result<Vec<SpineItem>, EpubError> {
    let spine = package
        .spine
        .iter()
        .filter_map(|reference| {
            let item = resolve_manifest_item(package, &reference.idref, archive)?;
            let mut properties = item.properties.clone();
            for property in &reference.properties {
                if !properties.contains(property) {
                    properties.push(property.clone());
                }
            }
            Some(SpineItem {
                id: SpineItemId::new(reference.idref.clone()).expect("validated manifest ID"),
                href: item.href.clone(),
                media_type: item.media_type.clone(),
                linear: reference.linear,
                properties,
            })
        })
        .collect::<Vec<_>>();
    if spine.is_empty() { return Err(EpubError::InvalidArchive("spine contains no available supported content".into())); }
    Ok(spine)
}

fn resolve_manifest_item<'a>(package: &'a PackageModel, id: &str, archive: &EpubArchive) -> Option<&'a ManifestItem> {
    let mut item = package.manifest.get(id)?;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        if (matches!(item.media_type.as_str(), "application/xhtml+xml" | "text/html" | "image/svg+xml")
            || presentation::bitmap(&item.media_type))
            && archive.entries.contains_key(item.href.path()) {
            return Some(item);
        }
        if !seen.insert(&item.id) { return None; }
        item = package.manifest.get(item.fallback.as_ref()?)?;
    }
    None
}

fn parse_epub_navigation(xml: &str, nav_url: &PublicationUrl) -> Result<Vec<TocEntry>, EpubError> {
    let document = Document::parse(xml)?;
    let nav = document.descendants().find(|node| {
        node.is_element()
            && node.tag_name().name() == "nav"
            && attribute_local(*node, "type")
                .is_some_and(|value| value.split_ascii_whitespace().any(|token| token == "toc"))
    });
    let Some(ordered_list) = nav.and_then(|node| direct_child(node, "ol")) else {
        return Ok(Vec::new());
    };
    parse_nav_list(ordered_list, nav_url)
}

fn parse_nav_list(
    list: Node<'_, '_>,
    nav_url: &PublicationUrl,
) -> Result<Vec<TocEntry>, EpubError> {
    list.children()
        .filter(|node| node.is_element() && node.tag_name().name() == "li")
        .map(|item| {
            let label_node = item
                .children()
                .find(|node| node.is_element() && matches!(node.tag_name().name(), "a" | "span"));
            let label = label_node
                .and_then(normalized_node_text)
                .unwrap_or_else(|| "Untitled section".into());
            let href = label_node
                .and_then(|node| attribute_local(node, "href"))
                .and_then(|value| nav_url.resolve(value).ok());
            let children = direct_child(item, "ol")
                .map(|nested| parse_nav_list(nested, nav_url))
                .transpose()?
                .unwrap_or_default();
            Ok(TocEntry {
                label,
                href,
                children,
            })
        })
        .collect()
}

fn parse_ncx(xml: &str, ncx_url: &PublicationUrl) -> Result<Vec<TocEntry>, EpubError> {
    let document = Document::parse(xml)?;
    let Some(nav_map) = document
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "navMap")
    else {
        return Ok(Vec::new());
    };
    parse_nav_points(nav_map, ncx_url)
}

fn parse_nav_points(
    parent: Node<'_, '_>,
    ncx_url: &PublicationUrl,
) -> Result<Vec<TocEntry>, EpubError> {
    parent
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "navPoint")
        .map(|point| {
            let label = point
                .descendants()
                .find(|node| node.is_element() && node.tag_name().name() == "navLabel")
                .and_then(|node| first_descendant_text(node, "text"))
                .unwrap_or_else(|| "Untitled section".into());
            let href = point
                .children()
                .find(|node| node.is_element() && node.tag_name().name() == "content")
                .and_then(|node| attribute_local(node, "src"))
                .and_then(|value| ncx_url.resolve(value).ok());
            Ok(TocEntry {
                label,
                href,
                children: parse_nav_points(point, ncx_url)?,
            })
        })
        .collect()
}

fn sanitize_and_validate_xml(
    xml: &str,
    href: &PublicationUrl,
    max_depth: usize,
) -> Result<String, EpubError> {
    let xml = escape_invalid_xml_ampersands(xml);
    let xml = xml.as_ref();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0_usize;
    let mut doctype_range = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(_)) => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err(EpubError::ResourceLimit(format!(
                        "XML depth exceeds {max_depth}: {href}"
                    )));
                }
            }
            Ok(Event::End(_)) => depth = depth.saturating_sub(1),
            Ok(Event::DocType(doctype)) => {
                // EPUB 2 content commonly declares the public XHTML or NCX DTD.
                // quick-xml does not load that external resource, and we remove the
                // declaration before handing the document to roxmltree. Internal
                // subsets remain forbidden because they can define custom entities.
                let doctype_bytes: &[u8] = doctype.as_ref();
                if doctype_bytes.contains(&b'[') {
                    return Err(EpubError::InvalidXml {
                        resource: href.to_string(),
                        message: "DOCTYPE internal subsets and entity declarations are disabled for untrusted EPUB XML"
                            .into(),
                    });
                }
                if doctype_range.is_some() {
                    return Err(EpubError::InvalidXml {
                        resource: href.to_string(),
                        message: "multiple DOCTYPE declarations are not allowed".into(),
                    });
                }
                let end = usize::try_from(reader.buffer_position()).unwrap_or(xml.len());
                let Some(start) = xml[..end].to_ascii_lowercase().rfind("<!doctype") else {
                    return Err(EpubError::InvalidXml {
                        resource: href.to_string(),
                        message: "failed to locate validated DOCTYPE".into(),
                    });
                };
                doctype_range = Some(start..end);
            }
            Ok(Event::Eof) => {
                let Some(range) = doctype_range else {
                    return Ok(xml.to_owned());
                };
                let mut sanitized = String::with_capacity(xml.len() - range.len());
                sanitized.push_str(&xml[..range.start]);
                sanitized.push_str(&xml[range.end..]);
                return Ok(sanitized);
            }
            Ok(_) => {}
            Err(error) => {
                return Err(EpubError::InvalidXml {
                    resource: href.to_string(),
                    message: error.to_string(),
                });
            }
        }
    }
}

fn escape_invalid_xml_ampersands(xml: &str) -> Cow<'_, str> {
    let mut sanitized = None::<String>;
    let mut copied_until = 0;

    for (index, _) in xml.match_indices('&') {
        if is_well_formed_xml_reference(&xml.as_bytes()[index + 1..]) {
            continue;
        }

        let output = sanitized.get_or_insert_with(|| String::with_capacity(xml.len() + 4));
        output.push_str(&xml[copied_until..index]);
        output.push_str("&amp;");
        copied_until = index + 1;
    }

    match sanitized {
        Some(mut sanitized) => {
            sanitized.push_str(&xml[copied_until..]);
            Cow::Owned(sanitized)
        }
        None => Cow::Borrowed(xml),
    }
}

fn is_well_formed_xml_reference(tail: &[u8]) -> bool {
    let Some(&first) = tail.first() else {
        return false;
    };

    if first == b'#' {
        let (digits, valid_digit): (&[u8], fn(&u8) -> bool) = match tail.get(1) {
            Some(b'x') => (&tail[2..], u8::is_ascii_hexdigit),
            _ => (&tail[1..], u8::is_ascii_digit),
        };
        let digit_count = digits.iter().take_while(|byte| valid_digit(byte)).count();
        return digit_count > 0 && digits.get(digit_count) == Some(&b';');
    }

    if !is_xml_name_start(first) {
        return false;
    }
    let name_length = tail
        .iter()
        .take_while(|&&byte| is_xml_name_character(byte))
        .count();
    tail.get(name_length) == Some(&b';')
}

fn is_xml_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b':')
}

fn is_xml_name_character(byte: u8) -> bool {
    is_xml_name_start(byte) || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
}

fn decode_xml(bytes: &[u8], href: &PublicationUrl) -> Result<String, EpubError> {
    if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(body, true, href);
    }
    if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(body, false, href);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(bytes.to_vec()).map_err(|error| EpubError::InvalidXml {
        resource: href.to_string(),
        message: format!("XML must use UTF-8 or UTF-16: {error}"),
    })
}

fn decode_utf16(
    bytes: &[u8],
    little_endian: bool,
    href: &PublicationUrl,
) -> Result<String, EpubError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(EpubError::InvalidXml {
            resource: href.to_string(),
            message: "UTF-16 XML has an odd byte length".into(),
        });
    }
    let words = bytes.chunks_exact(2).map(|chunk| {
        let pair = [chunk[0], chunk[1]];
        if little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    char::decode_utf16(words)
        .collect::<Result<String, _>>()
        .map_err(|error| EpubError::InvalidXml {
            resource: href.to_string(),
            message: format!("invalid UTF-16 XML: {error}"),
        })
}

fn ensure_compression_ratio(
    size: u64,
    compressed_size: u64,
    limits: EpubLimits,
    href: &PublicationUrl,
) -> Result<(), EpubError> {
    if size == 0 {
        return Ok(());
    }
    ensure_limit(
        compressed_size > 0 && size / compressed_size.max(1) <= limits.compression_ratio,
        format!(
            "entry compression ratio exceeds {}: {href}",
            limits.compression_ratio
        ),
    )
}

fn ensure_limit(condition: bool, message: impl Into<String>) -> Result<(), EpubError> {
    if condition {
        Ok(())
    } else {
        Err(EpubError::ResourceLimit(message.into()))
    }
}

fn required_attribute(
    node: Node<'_, '_>,
    name: &str,
    resource: &PublicationUrl,
) -> Result<String, EpubError> {
    attribute_local(node, name)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| EpubError::InvalidXml {
            resource: resource.to_string(),
            message: format!("{} element is missing {name}", node.tag_name().name()),
        })
}

fn attribute_local<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

fn token_attribute(node: Node<'_, '_>, name: &str) -> Vec<String> {
    attribute_local(node, name)
        .map(|value| value.split_ascii_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn direct_child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children()
        .find(|child| child.is_element() && child.tag_name().name() == name)
}

fn first_descendant_text(node: Node<'_, '_>, name: &str) -> Option<String> {
    node.descendants()
        .find(|child| child.is_element() && child.tag_name().name() == name)
        .and_then(normalized_node_text)
}

fn descendant_texts(node: Node<'_, '_>, name: &str) -> Vec<String> {
    node.descendants()
        .filter(|child| child.is_element() && child.tag_name().name() == name)
        .filter_map(normalized_node_text)
        .collect()
}

fn normalized_node_text(node: Node<'_, '_>) -> Option<String> {
    let text = node
        .descendants()
        .filter(roxmltree::Node::is_text)
        .filter_map(|descendant| descendant.text())
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn guess_media_type(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension);
    match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("xhtml" | "html" | "htm") => "application/xhtml+xml",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("otf") => "font/otf",
        Some("ttf") => "font/ttf",
        _ => "application/octet-stream",
    }
}

/// EPUB open and resource errors.
#[derive(Debug, Error)]
pub(super) enum EpubError {
    /// File-system access failed.
    #[error("EPUB I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// ZIP central directory or entry data was invalid.
    #[error("invalid EPUB ZIP: {0}")]
    Zip(#[from] zip::result::ZipError),
    /// XML tree parsing failed.
    #[error("invalid EPUB XML: {0}")]
    XmlTree(#[from] roxmltree::Error),
    /// A specific XML resource was invalid.
    #[error("invalid XML in {resource}: {message}")]
    InvalidXml {
        /// Resource being parsed.
        resource: String,
        /// Parser or validation detail.
        message: String,
    },
    /// ZIP structure or EPUB relationships were invalid.
    #[error("invalid EPUB archive: {0}")]
    InvalidArchive(String),
    /// A resource was not present in the archive.
    #[error("EPUB resource not found: {0}")]
    ResourceNotFound(String),
    /// A safety budget was exceeded.
    #[error("EPUB resource limit exceeded: {0}")]
    ResourceLimit(String),
    /// An intentionally unsupported container feature was encountered.
    #[error("unsupported EPUB feature: {0}")]
    Unsupported(String),
    /// Shared HTML reading-IR parsing failed.
    #[error(transparent)]
    Html(#[from] rebook_html::HtmlError),
    /// Format-neutral publication validation failed.
    #[error(transparent)]
    Publication(#[from] PublicationError),
}

impl EpubError {
    fn into_publication_error(self) -> PublicationError {
        match self {
            Self::ResourceNotFound(resource) => PublicationError::ResourceNotFound(resource),
            Self::ResourceLimit(message) => PublicationError::ResourceLimit(message),
            Self::Publication(error) => error,
            Self::Io(error) => PublicationError::Io(error.to_string()),
            other => PublicationError::InvalidPublication(other.to_string()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Cursor, Write};

    use image::{DynamicImage, ImageFormat};
    use rebook_publication::{
        Block, BookSource, Inline, PublicationUrl, RenditionLayout, TextBlockKind, TocEntry,
        promote_single_toc_root,
    };
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::{
        EpubError, EpubLimits, EpubOpenOptions, EpubPublication, ZIP_CENTRAL_HEADER_SIGNATURE,
        ZIP_CENTRAL_HEADER_SIZE, ZIP_SIGNATURE_SIZE, collect_note_section_paths, read_u16,
    };

    #[test]
    fn detects_and_renders_composed_cover_page_without_image_metadata() {
        let package = std::str::from_utf8(minimal_entries()[2].1)
            .unwrap()
            .replace("properties=\"cover-image\"", "");
        let page = r#"<html xmlns:epub="http://www.idpf.org/2007/ops"><body><section epub:type="cover"><h1>草枕</h1><p>夏目漱石</p></section></body></html>"#;
        let mut entries = minimal_entries();
        entries[2].1 = package.as_bytes();
        let chapter = entries
            .iter_mut()
            .find(|entry| entry.0 == "OPS/Text/chapter.xhtml")
            .unwrap();
        chapter.1 = page.as_bytes();
        let source = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        assert!(source.book().cover.is_none());
        assert_eq!(
            source.cover_page.as_ref().unwrap().path(),
            "OPS/Text/chapter.xhtml"
        );
        let cover = crate::cover::page_thumbnail(&source).unwrap();
        let image = image::load_from_memory(&cover).unwrap();
        assert_eq!((image.width(), image.height()), (420, 600));
        assert!(
            image
                .to_rgba8()
                .pixels()
                .any(|p| p.0[..3] != [255, 255, 255])
        );
    }

    #[test]
    fn discovers_epub2_guide_cover_outside_the_spine_and_ignores_unmarked_prose() {
        let mut entries = minimal_entries();
        let package = std::str::from_utf8(entries[2].1)
            .unwrap()
            .replace("properties=\"cover-image\"", "")
            .replace(
                "</package>",
                "<guide><reference type=\"cover\" href=\"title.xhtml\"/></guide></package>",
            );
        entries[2].1 = package.as_bytes();
        entries.push((
            "OPS/title.xhtml",
            b"<html><body><h1>Cover title</h1></body></html>",
            CompressionMethod::Deflated,
        ));
        let source = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        assert_eq!(
            source.cover_page.as_ref().unwrap().path(),
            "OPS/title.xhtml"
        );
        assert!(source.cover_section().unwrap().is_some());
        let source = EpubPublication::open_bytes(minimal_epub()).unwrap();
        assert!(source.cover_page.is_none());
    }

    #[test]
    fn reads_epub2_vendor_guide_cover_with_an_unrelated_image_name() {
        let mut entries = minimal_entries();
        let package = std::str::from_utf8(entries[2].1).unwrap()
            .replace("id=\"cover\" href=\"Images/cover.png\" media-type=\"image/png\" properties=\"cover-image\"",
                "id=\"coverimagestandard\" href=\"Images/cvi.png\" media-type=\"image/png\"")
            .replace("</package>", "<guide><reference type=\"other.ms-coverimage-standard\" href=\"Images/cvi.png\"/></guide></package>");
        entries[2].1 = package.as_bytes();
        let image = png(200, 300);
        entries[4] = ("OPS/Images/cvi.png", &image, CompressionMethod::Deflated);
        let book = crate::open_bytes(zip_entries(&entries), "vendor-cover.epub").unwrap();
        assert_eq!(book.book().cover.as_ref().unwrap().path(), "OPS/Images/cvi.png");
        assert!(book.cover_bytes().is_some());
    }

    #[test]
    fn cross_document_backlink_wraps_only_its_multiblock_footnote() {
        let mut entries = minimal_entries();
        let package = std::str::from_utf8(entries[2].1).unwrap()
            .replace("</manifest>", "<item id=\"next\" href=\"Text/next.xhtml\" media-type=\"application/xhtml+xml\"/></manifest>")
            .replace("</spine>", "<itemref idref=\"next\"/></spine>");
        entries[2].1 = package.as_bytes();
        entries[5].1 = br#"<html><body><h1 id="start">Chapter</h1>
            <p>Book text <a id="ref-b" href="next.xhtml#note-b"><sup>b</sup></a> continues.</p>
            <p>Other text <a id="other" href="next.xhtml#ordinary">[2]</a>.</p></body></html>"#;
        entries.push(("OPS/Text/next.xhtml", br#"<html><body>
            <div class="fn"><a id="note-b" href="chapter.xhtml#ref-b">b</a>
              <div>The body starts in a separate block.</div><p>A second paragraph.</p>
            </div><p><a id="ordinary" href="chapter.xhtml#other">[3]</a> Unrelated paragraph.</p>
            </body></html>"#, CompressionMethod::Deflated));
        let source = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        let chapter = source.parse_section(0).unwrap();
        let roles = chapter.blocks.iter().flat_map(Block::text_blocks)
            .flat_map(|t| t.content.iter().flat_map(Inline::text_runs))
            .filter(|r| r.link.is_some()).map(|r| r.style.link_role).collect::<Vec<_>>();
        assert_eq!(roles, [rebook_publication::LinkRole::FootnoteReference, rebook_publication::LinkRole::Normal]);
        let linked = source.parse_section(1).unwrap();
        let [Block::Note(note), Block::Text(ordinary)] = linked.blocks.as_slice() else {
            panic!("expected exactly one grouped note and an unrelated paragraph");
        };
        assert_eq!(note.kind, rebook_publication::NoteBlockKind::Definition);
        assert!(note.blocks.len() >= 2);
        assert_eq!(ordinary.kind, rebook_publication::TextBlockKind::Paragraph);
    }

    #[test]
    fn promotes_a_single_root_without_flattening_deeper_sections() {
        let entries = vec![TocEntry {
            label: "  STRUCTURED   Writing ".into(),
            href: Some(PublicationUrl::parse("index.xhtml").unwrap()),
            children: vec![
                TocEntry {
                    label: "Preface".into(),
                    href: Some(PublicationUrl::parse("preface.xhtml").unwrap()),
                    children: Vec::new(),
                },
                TocEntry {
                    label: "Introduction".into(),
                    href: Some(PublicationUrl::parse("intro.xhtml").unwrap()),
                    children: vec![TocEntry {
                        label: "Rhetoric".into(),
                        href: None,
                        children: Vec::new(),
                    }],
                },
            ],
        }];

        let promoted = promote_single_toc_root(entries);

        assert_eq!(promoted.len(), 2);
        assert_eq!(promoted[0].label, "Preface");
        assert_eq!(promoted[1].label, "Introduction");
        assert_eq!(promoted[1].children[0].label, "Rhetoric");
    }

    #[test]
    fn keeps_multiple_top_level_entries() {
        let entries = vec![
            TocEntry {
                label: "Part One".into(),
                href: None,
                children: Vec::new(),
            },
            TocEntry {
                label: "Part Two".into(),
                href: None,
                children: Vec::new(),
            },
        ];

        let retained = promote_single_toc_root(entries);

        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0].label, "Part One");
        assert_eq!(retained[1].label, "Part Two");
    }

    #[test]
    fn recognizes_only_exact_note_navigation_entries() {
        let entries = vec![
            TocEntry {
                label: "Back Matter".into(),
                href: None,
                children: vec![TocEntry {
                    label: " Notes: ".into(),
                    href: Some(PublicationUrl::parse("Text/notes.xhtml#start").unwrap()),
                    children: Vec::new(),
                }],
            },
            TocEntry {
                label: "作者附注".into(),
                href: Some(PublicationUrl::parse("Text/author-notes.xhtml").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Notes on the Translation".into(),
                href: Some(PublicationUrl::parse("Text/essay.xhtml").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Chapter One".into(),
                href: Some(PublicationUrl::parse("Text/chapter.xhtml#start").unwrap()),
                children: Vec::new(),
            },
            TocEntry {
                label: "Notes".into(),
                href: Some(PublicationUrl::parse("Text/chapter.xhtml#notes").unwrap()),
                children: Vec::new(),
            },
        ];

        let paths = collect_note_section_paths(&entries);
        assert!(paths.contains("Text/notes.xhtml"));
        assert!(paths.contains("Text/author-notes.xhtml"));
        assert!(!paths.contains("Text/essay.xhtml"));
        assert!(!paths.contains("Text/chapter.xhtml"));
    }

    #[test]
    fn marks_a_whole_note_resource_on_the_spine_descriptor() {
        let publication = EpubPublication::open_bytes(note_section_epub()).expect("valid EPUB");

        assert!(!publication.book().sections[0].is_note_section());
        assert!(publication.book().sections[1].is_note_section());
        let notes = publication.parse_section(1).expect("parsed notes section");
        assert!(notes.blocks.iter().all(|block| {
            matches!(
                block,
                Block::Note(note) if note.kind == rebook_publication::NoteBlockKind::Section
            )
        }));
    }

    #[test]
    fn opens_epub3_navigation_and_lazy_resources() {
        let bytes = minimal_epub();
        let publication = EpubPublication::open_bytes(bytes).expect("valid EPUB");

        assert_eq!(publication.book().metadata.title, "原生阅读器");
        assert_eq!(publication.book().metadata.authors, ["Rebook"]);
        assert_eq!(
            publication.book().cover.as_ref().map(PublicationUrl::path),
            Some("OPS/Images/cover.png")
        );
        assert_eq!(
            publication.book().metadata.layout,
            RenditionLayout::Reflowable
        );
        assert_eq!(publication.book().sections.len(), 1);
        assert_eq!(publication.book().table_of_contents[0].label, "第一章");

        let href = PublicationUrl::parse("OPS/Text/chapter.xhtml").expect("valid URL");
        let resource = publication.resource(&href).expect("chapter resource");
        assert!(String::from_utf8_lossy(&resource.bytes).contains("你好，Rust"));

        let section = publication.parse_section(0).expect("reading IR");
        assert!(matches!(section.blocks.first(), Some(Block::Text(_))));
        let cover = publication
            .resource(publication.book().cover.as_ref().expect("EPUB 3 cover"))
            .expect("cover resource");
        assert_eq!(cover.bytes.as_ref(), b"fake-png");
    }

    #[test]
    fn missing_content_div_ends_preserve_text_anchors_and_original_resource() {
        let html = r##"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Copyright</title></head><body><div class="outer" id="copyright"><div class="inner"><h1>版权信息</h1><p>书名：测试 &amp; 示例</p><p><em>作者</em><a href="#copyright">返回</a></p><!-- </div> --></body></html>"##;
        let mut entries = minimal_entries();
        for (name, bytes, _) in &mut entries {
            if *name == "OPS/Text/chapter.xhtml" {
                *bytes = html.as_bytes();
            }
        }
        let publication = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        let href = PublicationUrl::parse("OPS/Text/chapter.xhtml").unwrap();
        assert!(matches!(
            publication.archive.read_xml(&href),
            Err(EpubError::InvalidXml { .. })
        ));
        let section = publication.parse_section(0).expect("recovered content");
        assert!(
            section
                .anchors
                .iter()
                .any(|anchor| anchor.fragment == "copyright")
        );
        let text = section
            .blocks
            .iter()
            .filter_map(|block| {
                if let Block::Text(text) = block {
                    Some(text)
                } else {
                    None
                }
            })
            .flat_map(|block| &block.content)
            .filter_map(|inline| {
                if let Inline::Text(run) = inline {
                    Some(run.text.as_str())
                } else {
                    None
                }
            })
            .collect::<String>();
        assert!(text.contains("版权信息"));
        assert!(text.contains("书名：测试 & 示例"));
        assert!(text.contains("作者返回"));
        let original = publication.resource(&href).unwrap();
        assert_eq!(original.bytes.as_ref(), html.as_bytes());
        let repaired = publication.archive.read_content_xml(&href).unwrap();
        assert_eq!(repaired, html.replace("</body>", "</div></div></body>"));
    }

    #[test]
    fn promotes_only_exact_toc_targeted_paragraphs_to_headings() {
        let mut entries = minimal_entries();
        for (name, bytes, _) in &mut entries {
            match *name {
                "OPS/nav.xhtml" => {
                    *bytes = br#"<?xml version="1.0"?>
                    <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                      <body><nav epub:type="toc"><ol>
                        <li><a href="Text/chapter.xhtml#alignment">Alignment</a></li>
                        <li><a href="Text/chapter.xhtml#hierarchy">Hierarchy</a></li>
                        <li><a href="Text/chapter.xhtml#native">Native heading</a></li>
                      </ol></nav></body>
                    </html>"#;
                }
                "OPS/Text/chapter.xhtml" => {
                    *bytes = br#"<?xml version="1.0"?>
                    <html xmlns="http://www.w3.org/1999/xhtml"><body>
                      <p id="alignment" style="font-size: 0.8em; font-weight: normal"> ALIGNMENT </p>
                      <p id="hierarchy">Hierarchy in practice</p>
                      <h3 id="native">Native heading</h3>
                      <p>Body text.</p>
                    </body></html>"#;
                }
                _ => {}
            }
        }
        let publication = EpubPublication::open_bytes(zip_entries(&entries)).expect("valid EPUB");
        let section = publication.parse_section(0).expect("reading IR");
        let text_blocks = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(text_blocks[0].kind, TextBlockKind::Heading(1));
        assert_eq!(text_blocks[1].kind, TextBlockKind::Paragraph);
        assert_eq!(text_blocks[2].kind, TextBlockKind::Heading(3));
        let Inline::Text(alignment) = &text_blocks[0].content[0] else {
            panic!("heading should retain authored text");
        };
        assert!((alignment.style.size_scale - 0.8).abs() < 0.001);
        assert!(!alignment.style.bold);
    }

    #[test]
    fn promotes_a_path_only_toc_label_only_near_the_section_start() {
        let mut entries = minimal_entries();
        for (name, bytes, _) in &mut entries {
            match *name {
                "OPS/nav.xhtml" => {
                    *bytes = br#"<?xml version="1.0"?>
                    <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                      <body><nav epub:type="toc"><ol>
                        <li><a href="Text/chapter.xhtml">Introduction</a></li>
                      </ol></nav></body>
                    </html>"#;
                }
                "OPS/Text/chapter.xhtml" => {
                    *bytes = br#"<?xml version="1.0"?>
                    <html xmlns="http://www.w3.org/1999/xhtml"><body>
                      <p>Introduction</p><p>Body text.</p>
                    </body></html>"#;
                }
                _ => {}
            }
        }
        let publication = EpubPublication::open_bytes(zip_entries(&entries)).expect("valid EPUB");
        let section = publication.parse_section(0).expect("reading IR");

        assert!(matches!(
            section.blocks.first(),
            Some(Block::Text(text)) if text.kind == TextBlockKind::Heading(1)
        ));
    }

    #[test]
    fn rejects_archive_entries_that_escape_the_root() {
        let bytes = zip_entries(&[("../evil", b"escape", CompressionMethod::Stored)]);
        let error = EpubPublication::open_bytes(bytes).expect_err("unsafe path must fail");
        assert!(matches!(error, EpubError::Publication(_)));
    }

    #[test]
    fn recovers_resources_from_real_local_headers_when_central_offsets_are_wrong() {
        let mut bytes = minimal_epub();
        corrupt_central_offset(&mut bytes, "OPS/Text/chapter.xhtml");

        let publication = EpubPublication::open_bytes(bytes)
            .expect("local-header recovery should open the publication");
        let chapter = PublicationUrl::parse("OPS/Text/chapter.xhtml").expect("chapter URL");
        let resource = publication
            .resource(&chapter)
            .expect("chapter should be recovered by name");

        assert!(!resource.bytes.is_empty());
        assert!(
            !publication
                .parse_section(0)
                .expect("recovered chapter should parse")
                .blocks
                .is_empty()
        );
    }

    #[test]
    fn rejects_conflicting_zip_headers_even_when_another_entry_requires_recovery() {
        for recover in [false, true] {
            // Name, CRC, method, descriptor flag, timestamp and uncompressed size.
            for field in [46, 16, 10, 8, 12, 24] {
                let mut bytes = minimal_epub();
                if recover {
                    corrupt_central_offset(&mut bytes, "OPS/package.opf");
                }
                crate::zip_tests::central_header_mut(&mut bytes, "OPS/Images/cover.png")[field] ^=
                    if field == 8 { 8 } else { 1 };
                let error = super::EpubArchive::new(bytes.into(), EpubLimits::default())
                    .expect_err(
                        "conflicting metadata must not fall back to unchecked local headers",
                    );
                assert!(
                    matches!(error, EpubError::InvalidArchive(_)),
                    "field {field}, recovery {recover}: {error}"
                );
            }
        }
    }

    #[test]
    fn recovery_does_not_interpret_zip_signatures_inside_stored_resources() {
        let nested = crate::zip_tests::zip_entries(&[("unlisted.txt", b"nested")]);
        let mut entries = minimal_entries();
        entries.push(("OPS/nested.zip", &nested, CompressionMethod::Stored));
        let mut bytes = zip_entries(&entries);
        corrupt_central_offset(&mut bytes, "OPS/package.opf");
        let archive = super::EpubArchive::new(bytes.into(), EpubLimits::default())
            .expect("a nested archive is payload, not a conflicting outer entry");
        assert_eq!(
            archive
                .read(&PublicationUrl::parse("OPS/nested.zip").unwrap())
                .unwrap(),
            nested
        );
    }

    #[test]
    fn recovery_does_not_interpret_zip_signatures_inside_archive_comments() {
        let comment = crate::zip_tests::zip_entries(&[("unlisted.txt", b"comment")]);
        for conflict in [false, true] {
            let mut bytes = minimal_epub();
            corrupt_central_offset(&mut bytes, "OPS/package.opf");
            if conflict {
                crate::zip_tests::central_header_mut(&mut bytes, "OPS/Images/cover.png")[46] ^= 1;
            }
            let eocd = bytes.len() - super::ZIP_EOCD_SIZE;
            bytes[eocd + 20..eocd + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&comment);
            let result = super::EpubArchive::new(bytes.into(), EpubLimits::default());
            if conflict {
                assert!(
                    result.is_err(),
                    "a nested EOCD must not hide conflicting outer headers"
                );
            } else {
                result.expect("an archive comment cannot introduce a conflicting entry");
            }
        }
    }

    #[test]
    fn streamed_zip_data_descriptors_remain_readable_after_offset_recovery() {
        let mut writer = ZipWriter::new_stream(Vec::new());
        for (name, body, method) in minimal_entries() {
            writer
                .start_file(
                    name,
                    SimpleFileOptions::default().compression_method(method),
                )
                .unwrap();
            writer.write_all(body).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        for recover in [false, true] {
            let mut bytes = bytes.clone();
            if recover {
                corrupt_central_offset(&mut bytes, "OPS/package.opf");
            }
            let publication = EpubPublication::open_bytes(bytes)
                .expect("zero local sizes and CRC are valid with a data descriptor");
            assert!(!publication.parse_section(0).unwrap().blocks.is_empty());
        }
    }

    #[test]
    fn rejects_declared_uncompressed_size_over_budget() {
        let bytes = minimal_epub();
        let options = EpubOpenOptions {
            limits: EpubLimits {
                total_uncompressed_bytes: 128,
                ..EpubLimits::default()
            },
            strict_container: false,
        };
        let error = EpubPublication::open_bytes_with_options(bytes, options)
            .expect_err("budget must be enforced");
        assert!(matches!(error, EpubError::ResourceLimit(_)));
    }

    #[test]
    fn strict_mode_rejects_a_compressed_mimetype_entry() {
        let entries = minimal_entries();
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes, _) in entries {
            writer
                .start_file(
                    name,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
                )
                .expect("start entry");
            writer.write_all(bytes).expect("write entry");
        }
        let bytes = writer.finish().expect("finish ZIP").into_inner();
        let error = EpubPublication::open_bytes_with_options(
            bytes,
            EpubOpenOptions {
                strict_container: true,
                ..EpubOpenOptions::default()
            },
        )
        .expect_err("strict mode must reject invalid mimetype placement");
        assert!(matches!(error, EpubError::InvalidArchive(_)));
    }

    #[test]
    fn falls_back_to_epub2_ncx_navigation() {
        let publication = EpubPublication::open_bytes(zip_entries(&epub2_entries()))
            .expect("valid EPUB 2 publication");

        assert_eq!(publication.book().table_of_contents[0].label, "NCX 第一章");
        assert_eq!(
            publication.book().cover.as_ref().map(PublicationUrl::path),
            Some("OPS/Images/cover.jpg")
        );
        assert_eq!(
            publication.book().table_of_contents[0]
                .href
                .as_ref()
                .expect("NCX href")
                .to_string(),
            "OPS/Text/chapter.xhtml#start"
        );
    }

    #[test]
    fn rejects_doctype_internal_subset_before_tree_parsing() {
        let mut entries = minimal_entries();
        entries[1] = (
            "META-INF/container.xml",
            br#"<?xml version="1.0"?><!DOCTYPE container [<!ENTITY injected "unsafe">]><container><rootfiles><rootfile full-path="OPS/package.opf"/></rootfiles></container>"#,
            CompressionMethod::Deflated,
        );
        let error = EpubPublication::open_bytes(zip_entries(&entries))
            .expect_err("DOCTYPE internal subset must fail");

        assert!(matches!(error, EpubError::InvalidXml { .. }));
        assert!(error.to_string().contains("internal subsets"));
    }

    #[test]
    fn allows_plain_html_doctype_for_xhtml_navigation() {
        let mut entries = minimal_entries();
        entries[3] = (
            "OPS/nav.xhtml",
            r#"<?xml version="1.0"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
              <body><nav epub:type="toc"><ol><li><a href="Text/chapter.xhtml#start">第一章</a></li></ol></nav></body>
            </html>"#
                .as_bytes(),
            CompressionMethod::Deflated,
        );

        let publication = EpubPublication::open_bytes(zip_entries(&entries))
            .expect("plain HTML DOCTYPE in XHTML navigation must be accepted");

        assert_eq!(publication.book().table_of_contents[0].label, "第一章");
    }

    #[test]
    fn allows_xhtml_doctype_with_external_identifier_without_loading_it() {
        let mut entries = minimal_entries();
        entries[3] = (
            "OPS/nav.xhtml",
            r#"<?xml version="1.0"?><!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd"><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="Text/chapter.xhtml#start">第一章</a></li></ol></nav></body></html>"#.as_bytes(),
            CompressionMethod::Deflated,
        );
        let publication = EpubPublication::open_bytes(zip_entries(&entries))
            .expect("external XHTML DOCTYPE must be stripped without being loaded");

        assert_eq!(publication.book().table_of_contents[0].label, "第一章");
    }

    #[test]
    fn allows_epub2_ncx_public_doctype_without_loading_it() {
        let mut entries = epub2_entries();
        entries[3] = (
            "OPS/toc.ncx",
            r#"<?xml version="1.0"?><!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd"><ncx><navMap><navPoint><navLabel><text>第一章</text></navLabel><content src="Text/chapter.xhtml#start"/></navPoint></navMap></ncx>"#.as_bytes(),
            CompressionMethod::Deflated,
        );

        let publication = EpubPublication::open_bytes(zip_entries(&entries))
            .expect("EPUB 2 NCX public DOCTYPE must be stripped without being loaded");

        assert_eq!(publication.book().table_of_contents[0].label, "第一章");
    }

    #[test]
    fn escapes_bare_ampersands_in_xhtml_text() {
        let mut entries = minimal_entries();
        entries[5] = (
            "OPS/Text/chapter.xhtml",
            br"<html><body><p>symbols: *&@, valid: &amp;, numeric: &#38;</p></body></html>",
            CompressionMethod::Deflated,
        );

        let publication = EpubPublication::open_bytes(zip_entries(&entries))
            .expect("publication with recoverable XHTML must open");

        publication
            .parse_section(0)
            .expect("bare ampersands in XHTML text must be escaped");
    }

    #[test]
    fn classifies_only_extremely_thin_small_images_as_decorative_separators() {
        let thin = png(78, 6);
        let formula = png(150, 14);
        let mut entries: Vec<(&str, &[u8], CompressionMethod)> = minimal_entries();
        entries.extend([
            (
                "OPS/Text/rule.png",
                thin.as_slice(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Text/formula.png",
                formula.as_slice(),
                CompressionMethod::Deflated,
            ),
        ]);
        let publication = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();

        assert!(
            publication.is_decorative_separator_image(
                &PublicationUrl::parse("OPS/Text/rule.png").unwrap()
            )
        );
        assert!(!publication.is_decorative_separator_image(
            &PublicationUrl::parse("OPS/Text/formula.png").unwrap()
        ));
    }

    #[test]
    fn recovers_small_image_list_markers_through_the_archive_metadata_reader() {
        let marker = png(9, 10);
        let chapter = br#"<html><body><p>Use two resources:</p><div>
            <p class="bulllist"><a id="first"/><img src="marker.png"/>&#160;First resource.</p>
            <p class="bulllist"><img src="marker.png"/>&#160;Second resource.</p>
            </div></body></html>"#;
        let mut entries = minimal_entries();
        entries[5] = (
            "OPS/Text/chapter.xhtml",
            chapter,
            CompressionMethod::Deflated,
        );
        entries.push(("OPS/Text/marker.png", &marker, CompressionMethod::Deflated));
        let publication = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        let section = publication.parse_section(0).unwrap();
        let items: Vec<_> = section
            .blocks
            .iter()
            .filter_map(|block| match block {
                rebook_publication::Block::Text(text)
                    if matches!(
                        text.kind,
                        rebook_publication::TextBlockKind::ListItem { .. }
                    ) =>
                {
                    Some(text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].style.authored_list_marker, Some(1));
        assert_eq!(items[0].style.list_group, items[1].style.list_group);
        assert!(matches!(
            items[0].content[0],
            rebook_publication::Inline::Image(_)
        ));
        assert!(
            section
                .anchors
                .iter()
                .any(|anchor| anchor.fragment == "first")
        );
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(width, height)
            .write_to(&mut output, ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    #[test]
    fn table_product_images_survive_parsing_layout_and_display_compilation() {
        let page = br#"<html><head><style>
            img { display: block; width: 100%; }
        </style></head><body><table>
            <tr><td/><td><div><img src="../Images/cleanser.png"/></div></td>
                <td><div><img src="../Images/moisturizer.png"/></div></td>
                <td><div><img src="../Images/sunscreen.png"/></div></td>
                <td><div><img src="../Images/serum.png"/></div></td></tr>
            <tr><td/><td>CLEANSER</td><td>MOISTURIZER</td><td>SUNSCREEN</td><td>SERUM</td></tr>
            <tr><td>Protect</td><td>Removes substances</td><td>Protects skin</td>
                <td>Blocks UV</td><td>Adds ingredients</td></tr>
        </table></body></html>"#;
        let mut entries = minimal_entries();
        entries
            .iter_mut()
            .find(|entry| entry.0 == "OPS/Text/chapter.xhtml")
            .unwrap()
            .1 = page;
        let image = png(40, 120);
        entries.extend([
            (
                "OPS/Images/cleanser.png",
                image.as_slice(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Images/moisturizer.png",
                image.as_slice(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Images/sunscreen.png",
                image.as_slice(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Images/serum.png",
                image.as_slice(),
                CompressionMethod::Deflated,
            ),
        ]);
        let source = EpubPublication::open_bytes(zip_entries(&entries)).unwrap();
        let section = source.parse_section(0).unwrap();
        let [Block::Table(table)] = section.blocks.as_slice() else {
            panic!("expected one table containing its product images");
        };
        verify_product_image_table(&source, table);
    }

    fn verify_product_image_table(source: &dyn BookSource, table: &rebook_publication::TableBlock) {
        use rebook_layout::{
            LayoutEngine, LayoutViewport, PageItem, ReaderStyle, ReaderTypesetting, SpreadMode,
        };
        use rebook_renderer::DisplayListCompiler;

        assert!(table.rows[0].cells[0].text.content.is_empty());
        assert_eq!(
            table.rows[0]
                .cells
                .iter()
                .flat_map(|cell| &cell.text.content)
                .filter(|inline| matches!(inline, Inline::Image(_)))
                .count(),
            4
        );
        let mut engine = LayoutEngine::new();
        for unified in [false, true] {
            for (width, font_size) in [(600, 16.0), (1000, 24.0)] {
                let mut style = ReaderStyle {
                    spread: SpreadMode::Single,
                    typesetting: if unified {
                        ReaderTypesetting::unified()
                    } else {
                        ReaderTypesetting::default()
                    },
                    ..ReaderStyle::default()
                };
                style.typography.font_size = font_size;
                let layout = engine
                    .layout_blocks(
                        source,
                        &[Block::Table(table.clone())],
                        LayoutViewport::new(width, 1600).unwrap(),
                        &style,
                    )
                    .unwrap();
                let mut images = 0;
                for page in &layout.pages {
                    let display = DisplayListCompiler.compile(page);
                    images += display.image_data().count();
                    for item in &page.items {
                        let PageItem::Table(table) = item else {
                            continue;
                        };
                        for cell in &table.cells {
                            let Some(text) = &cell.text else {
                                continue;
                            };
                            if unified {
                                for line in text.layout.lines() {
                                    assert!(
                                        line.metrics().offset + line.metrics().advance
                                            - line.metrics().hanging_advance
                                            <= text.available_width + 0.5,
                                        "table text overflow: viewport {width}, font {font_size}, available {}, advance {}, text {:?}",
                                        text.available_width,
                                        line.metrics().advance,
                                        &text.text[line.text_range()]
                                    );
                                }
                            }
                            for image in &*text.inline_images {
                                assert!(image.width <= text.available_width + 0.01);
                                assert!(image.height <= cell.height + 0.01);
                                assert!(!image.image.pixels.is_empty());
                            }
                        }
                    }
                }
                assert_eq!(
                    images, 4,
                    "all four product images must reach the display list"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires TORTO_PERF_BOOK pointing to The Science of Beauty"]
    fn local_science_of_beauty_product_table_images() {
        let opened = crate::open_file(std::path::PathBuf::from(
            std::env::var_os("TORTO_PERF_BOOK").expect("TORTO_PERF_BOOK"),
        ))
        .unwrap();
        let source = opened.source();
        let index = source
            .book()
            .sections
            .iter()
            .position(|section| {
                section
                    .href
                    .path()
                    .ends_with("056-057_Need-skincare_Cleansers.xhtml")
            })
            .expect("skincare chapter");
        let section = source.parse_section(index).unwrap();
        let table = section
            .blocks
            .iter()
            .find_map(|block| {
                let Block::Table(table) = block else {
                    return None;
                };
                table
                    .rows
                    .iter()
                    .flat_map(|row| &row.cells)
                    .any(|cell| {
                        cell.text.content.iter().any(|inline| {
                            matches!(inline, Inline::Image(run)
                    if run.image.href.path().ends_with("Page-057_1.png"))
                        })
                    })
                    .then_some(table)
            })
            .expect("What skincare can do table with its product pictures");
        verify_product_image_table(source.as_ref(), table);

        if let Some(output) = std::env::var_os("TORTO_TABLE_PREVIEW") {
            use anyrender::ImageRenderer;
            use anyrender_vello_cpu::VelloCpuImageRenderer;
            use rebook_layout::{
                LayoutEngine, LayoutViewport, ReaderStyle, ReaderTypesetting, SpreadMode,
            };
            use rebook_renderer::DisplayListCompiler;
            let mut style = ReaderStyle {
                spread: SpreadMode::Single,
                typesetting: ReaderTypesetting::unified(),
                ..ReaderStyle::default()
            };
            style.typography.font_size = 24.0;
            let layout = LayoutEngine::new()
                .layout_blocks(
                    source.as_ref(),
                    &[Block::Table(table.clone())],
                    LayoutViewport::new(1200, 1600).unwrap(),
                    &style,
                )
                .unwrap();
            assert_eq!(layout.pages.len(), 1);
            let display = DisplayListCompiler.compile(&layout.pages[0]);
            let mut renderer = VelloCpuImageRenderer::new(1200, 1600);
            let mut pixels = Vec::new();
            renderer.render_to_vec(
                |scene| display.paint_scaled_at(scene, 1.0, 0.0, 0.0),
                &mut pixels,
            );
            image::RgbaImage::from_raw(1200, 1600, pixels)
                .unwrap()
                .save(output)
                .unwrap();
        }
    }

    pub(crate) fn minimal_epub() -> Vec<u8> {
        zip_entries(&minimal_entries())
    }

    pub(crate) fn note_section_epub() -> Vec<u8> {
        zip_entries(&[
            ("mimetype", b"application/epub+zip", CompressionMethod::Stored),
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?>
                <container xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
                  <rootfiles><rootfile full-path="OPS/package.opf" media-type="application/oebps-package+xml"/></rootfiles>
                </container>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/package.opf",
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
                  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                    <dc:identifier id="book-id">urn:uuid:notes-test</dc:identifier>
                    <dc:title>Notes test</dc:title><dc:language>en</dc:language>
                  </metadata>
                  <manifest>
                    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                    <item id="chapter" href="Text/chapter.xhtml" media-type="application/xhtml+xml"/>
                    <item id="notes" href="Text/notes.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="chapter"/><itemref idref="notes"/></spine>
                </package>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/nav.xhtml",
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                  <body><nav epub:type="toc"><ol>
                    <li><a href="Text/chapter.xhtml">Chapter</a></li>
                    <li><a href="Text/notes.xhtml">Notes</a></li>
                  </ol></nav></body>
                </html>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Text/chapter.xhtml",
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter</h1><p>Body.</p></body></html>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Text/notes.xhtml",
                br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Notes</h1><p id="note-1">1. A note.</p></body></html>"#,
                CompressionMethod::Deflated,
            ),
        ])
    }

    pub(crate) fn minimal_entries() -> Vec<(&'static str, &'static [u8], CompressionMethod)> {
        vec![
            ("mimetype", b"application/epub+zip", CompressionMethod::Stored),
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?>
                <container xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
                  <rootfiles><rootfile full-path="OPS/package.opf" media-type="application/oebps-package+xml"/></rootfiles>
                </container>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/package.opf",
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
                  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                    <dc:identifier id="book-id">urn:uuid:test</dc:identifier>
                    <dc:title>原生阅读器</dc:title><dc:creator>Rebook</dc:creator><dc:language>zh-CN</dc:language>
                  </metadata>
                  <manifest>
                    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                    <item id="cover" href="Images/cover.png" media-type="image/png" properties="cover-image"/>
                    <item id="chapter" href="Text/chapter.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="chapter"/></spine>
                </package>"#
                    .as_bytes(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/nav.xhtml",
                r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                  <body><nav epub:type="toc"><ol><li><a href="Text/chapter.xhtml#start">第一章</a></li></ol></nav></body>
                </html>"#
                    .as_bytes(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Images/cover.png",
                b"fake-png",
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Text/chapter.xhtml",
                r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1 id="start">第一章</h1><p>你好，Rust。</p></body></html>"#
                    .as_bytes(),
                CompressionMethod::Deflated,
            ),
        ]
    }

    fn epub2_entries() -> Vec<(&'static str, &'static [u8], CompressionMethod)> {
        vec![
            ("mimetype", b"application/epub+zip", CompressionMethod::Stored),
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OPS/package.opf"/></rootfiles></container>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/package.opf",
                br#"<?xml version="1.0"?>
                <package version="2.0">
                  <metadata><title>EPUB 2</title><meta name="cover" content="cover-art"/></metadata>
                  <manifest>
                    <item id="chapter" href="Text/chapter.xhtml" media-type="application/xhtml+xml"/>
                    <item id="cover-art" href="Images/cover.jpg" media-type="image/jpeg"/>
                    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
                  </manifest>
                  <spine toc="ncx"><itemref idref="chapter"/></spine>
                </package>"#,
                CompressionMethod::Deflated,
            ),
            (
                "OPS/toc.ncx",
                r#"<?xml version="1.0"?><ncx><navMap>
                  <navPoint><navLabel><text>NCX 第一章</text></navLabel>
                    <content src="Text/chapter.xhtml#start"/>
                  </navPoint>
                </navMap></ncx>"#
                    .as_bytes(),
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Images/cover.jpg",
                b"fake-jpeg",
                CompressionMethod::Deflated,
            ),
            (
                "OPS/Text/chapter.xhtml",
                br#"<html><body><h1 id="start">Chapter</h1></body></html>"#,
                CompressionMethod::Deflated,
            ),
        ]
    }

    pub(crate) fn zip_entries(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes, compression) in entries {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(*compression),
                )
                .expect("start entry");
            writer.write_all(bytes).expect("write entry");
        }
        writer.finish().expect("finish ZIP").into_inner()
    }

    pub(crate) fn corrupt_central_offset(bytes: &mut [u8], target: &str) {
        for position in 0..bytes.len().saturating_sub(ZIP_CENTRAL_HEADER_SIZE) {
            if bytes[position..position + ZIP_SIGNATURE_SIZE] != ZIP_CENTRAL_HEADER_SIGNATURE {
                continue;
            }
            let Some(name_length) = read_u16(bytes, position + 28).map(usize::from) else {
                continue;
            };
            let name_start = position + ZIP_CENTRAL_HEADER_SIZE;
            let Some(name_end) = name_start.checked_add(name_length) else {
                continue;
            };
            if bytes.get(name_start..name_end) != Some(target.as_bytes()) {
                continue;
            }
            bytes[position + 42..position + 46].copy_from_slice(&123_u32.to_le_bytes());
            return;
        }
        panic!("central directory entry not found: {target}");
    }
}
