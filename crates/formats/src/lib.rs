//! Format detection and direct publication sources for desktop e-book formats.
//!
//! Every parser implements the format-neutral [`BookSource`] boundary. EPUB
//! retains its archive-backed source, while MOBI/KF8, FB2, and CBZ construct
//! their publication descriptors, lazy sections, and resources directly.

mod cbz;
mod reading_cache;
pub use reading_cache::open_kindle_for_import;
mod chm;
mod continuations;
mod cover;
mod epub;
pub use epub::directory::{is_epub_directory, pack_epub_directory};
mod fb2;
mod fixed;
mod font_metadata;
mod font_data;
mod svg;
mod typography;
#[cfg(test)]
mod font_size_tests;
#[cfg(test)]
mod authored_style_tests;
mod html_context;
mod kf8;
mod lit;
mod markup;
mod markdown;
pub use markdown::{markdown_image_paths, read_markdown_for_import};
mod mobi;
mod numeric_attributes;
mod pdf;
pub mod reflow;
#[cfg(test)]
mod reflow_format_tests;
mod source;
mod txt;
mod xml;
#[cfg(test)]
mod zip_tests;

use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use rebook_publication::{Book, BookSource, PublicationError};
use thiserror::Error;

use self::epub::{EpubError, EpubPublication};

pub use self::html_context::HtmlContext;
pub use self::pdf::set_pdf_cjk_fallback_provider;
pub use self::pdf::reflow as pdf_reflow;
pub use self::pdf::{PdfTimingSink, set_pdf_timing_sink};

/// E-book formats supported by the desktop application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookFormat {
    Epub,
    Mobi,
    Azw,
    Azw3,
    Fb2,
    Fbz,
    Cbz,
    Chm,
    Lit,
    Txt,
    Markdown,
    MarkdownZip,
    Pdf,
}

impl BookFormat {
    /// Detects a supported format from a source file name.
    pub fn from_file_name(file_name: &str) -> Option<Self> {
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".fb2.zip") {
            return Some(Self::Fbz);
        }
        let extension = Path::new(&lower).extension()?.to_str()?;
        match extension {
            "epub" => Some(Self::Epub),
            "mobi" => Some(Self::Mobi),
            "azw" => Some(Self::Azw),
            "azw3" => Some(Self::Azw3),
            "fb2" => Some(Self::Fb2),
            "fbz" => Some(Self::Fbz),
            "cbz" => Some(Self::Cbz),
            "chm" => Some(Self::Chm),
            "lit" => Some(Self::Lit),
            "txt" => Some(Self::Txt),
            "md" | "markdown" => Some(Self::Markdown),
            "mdz" | "zip" => Some(Self::MarkdownZip),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    pub fn is_markdown(self) -> bool {
        matches!(self, Self::Markdown | Self::MarkdownZip)
    }

    /// Short display label used by the shelf and reader sidebar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Epub => "EPUB",
            Self::Mobi => "MOBI",
            Self::Azw => "AZW",
            Self::Azw3 => "AZW3",
            Self::Fb2 => "FB2",
            Self::Fbz => "FBZ",
            Self::Cbz => "CBZ",
            Self::Chm => "CHM",
            Self::Lit => "LIT",
            Self::Txt => "TXT",
            Self::Markdown | Self::MarkdownZip => "Markdown",
            Self::Pdf => "PDF",
        }
    }

    /// Extension used for the managed library copy.
    pub const fn storage_extension(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Mobi => "mobi",
            Self::Azw => "azw",
            Self::Azw3 => "azw3",
            Self::Fb2 => "fb2",
            Self::Fbz => "fbz",
            Self::Cbz => "cbz",
            Self::Chm => "chm",
            Self::Lit => "lit",
            Self::Txt => "txt",
            Self::Markdown => "md",
            Self::MarkdownZip => "mdz",
            Self::Pdf => "pdf",
        }
    }
}

impl fmt::Display for BookFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// A detected source opened against the common desktop publication contract.
pub struct OpenedPublication {
    format: BookFormat,
    source: Arc<dyn BookSource>,
    cover_bytes: Option<Vec<u8>>,
}

impl OpenedPublication {
    pub const fn format(&self) -> BookFormat {
        self.format
    }

    pub fn book(&self) -> &Book {
        self.source.book()
    }

    pub fn source(&self) -> Arc<dyn BookSource> {
        Arc::clone(&self.source)
    }

    pub fn cover_bytes(&self) -> Option<&[u8]> {
        self.cover_bytes.as_deref()
    }
}

/// Publisher and release date for a local shelf entry. Blocking, without
/// constructing a reading session, extracting covers or loading chapters.
pub fn publication_details(path: &Path) -> Result<rebook_publication::MetadataDetails, FormatError> {
    let format = path.file_name().and_then(|s| s.to_str()).and_then(BookFormat::from_file_name);
    Ok(match format {
        Some(BookFormat::Epub) => epub::metadata_only(epub::Storage::open(path)?)?.details,
        Some(format @ (BookFormat::Mobi | BookFormat::Azw | BookFormat::Azw3)) => {
            kf8::metadata(&fs::read(path)?, format)?.details
        }
        Some(format @ (BookFormat::Markdown | BookFormat::MarkdownZip)) => {
            markdown::metadata_only(fs::read(path)?, format)?.details
        }
        Some(BookFormat::Fb2 | BookFormat::Fbz) => fb2::publication_details(&fs::read(path)?)?,
        _ => Default::default(),
    })
}

/// Opens a supported local e-book file.
pub fn open_file(path: impl AsRef<Path>) -> Result<OpenedPublication, FormatError> {
    let path = path.as_ref();
    if let Some(name) = path.file_name().and_then(|s| s.to_str())
        && BookFormat::from_file_name(name).is_some_and(|format| format.is_markdown())
    {
        return open_bytes(read_markdown_for_import(path, || false)?, name);
    }
    open_file_with_options(path, true, None)
}

/// Opens a shelf-managed book without reloading its cover or recomputing the
/// content-derived PDF identity established during import.
pub fn open_file_for_reading(
    path: impl AsRef<Path>,
    known_publication_id: Option<&str>,
) -> Result<OpenedPublication, FormatError> {
    open_file_with_options(path, false, known_publication_id)
}

/// Opens a local publication using a disposable, content-addressed
/// descriptor and section cache. Cache errors always fall back to the parser.
/// This function performs blocking work and belongs on the opening worker.
pub fn open_file_for_reading_cached(
    path: impl AsRef<Path>,
    known_publication_id: Option<&str>,
    cache_directory: impl AsRef<Path>,
) -> Result<OpenedPublication, FormatError> {
    reading_cache::open(path.as_ref(), known_publication_id, cache_directory.as_ref())
}

fn open_file_with_options(
    path: impl AsRef<Path>,
    load_cover: bool,
    known_publication_id: Option<&str>,
) -> Result<OpenedPublication, FormatError> {
    let path = path.as_ref();
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| FormatError::UnsupportedFormat(path.display().to_string()))?;
    let format = BookFormat::from_file_name(file_name)
        .ok_or_else(|| FormatError::UnsupportedFormat(file_name.to_owned()))?;
    let source: Arc<dyn BookSource> = match format {
        BookFormat::Epub => Arc::new(
            epub::Storage::open(path)
                .and_then(EpubPublication::open_storage)
                .map_err(|error| FormatError::Epub(error.to_string()))?,
        ),
        BookFormat::Chm => Arc::new(chm::open_path(path, file_name)?),
        BookFormat::Pdf => {
            let bytes = fs::read(path)?;
            Arc::new(if let Some(publication_id) = known_publication_id {
                pdf::open_with_id(bytes, file_name, publication_id)?
            } else {
                pdf::open(bytes, file_name)?
            })
        }
        _ => open_shared_source(fs::read(path)?.into(), file_name, format)?,
    };
    Ok(finish_open(format, source, load_cover))
}

/// Opens immutable source bytes using a file name for format detection.
pub fn open_bytes(
    bytes: impl Into<Arc<[u8]>>,
    file_name: &str,
) -> Result<OpenedPublication, FormatError> {
    let format = BookFormat::from_file_name(file_name)
        .ok_or_else(|| FormatError::UnsupportedFormat(file_name.to_owned()))?;
    let bytes = bytes.into();
    // A managed snapshot with local images keeps the user's original display
    // name in the sync manifest, but carries a self-contained ZIP payload.
    let format = if format == BookFormat::Markdown && bytes.starts_with(b"PK\x03\x04") {
        BookFormat::MarkdownZip
    } else { format };
    let source = match format {
        BookFormat::Chm => {
            Arc::new(chm::open_bytes(bytes.as_ref(), file_name)?) as Arc<dyn BookSource>
        }
        BookFormat::Pdf => Arc::new(pdf::open_shared(bytes, file_name)?) as Arc<dyn BookSource>,
        _ => open_shared_source(bytes, file_name, format)?,
    };
    Ok(finish_open(format, source, true))
}

fn open_shared_source(
    bytes: Arc<[u8]>,
    file_name: &str,
    format: BookFormat,
) -> Result<Arc<dyn BookSource>, FormatError> {
    let source: Arc<dyn BookSource> = match format {
        BookFormat::Epub => Arc::new(EpubPublication::open_bytes(bytes)?),
        BookFormat::Mobi | BookFormat::Azw | BookFormat::Azw3 => {
            Arc::new(mobi::open(bytes.as_ref(), file_name, format)?)
        }
        BookFormat::Fb2 | BookFormat::Fbz => Arc::new(fb2::open(bytes.as_ref(), file_name)?),
        BookFormat::Cbz => Arc::new(cbz::open(bytes.as_ref(), file_name)?),
        BookFormat::Chm => Arc::new(chm::open_bytes(bytes.as_ref(), file_name)?),
        BookFormat::Lit => Arc::new(lit::open(&bytes, file_name)?),
        BookFormat::Txt => Arc::new(txt::open(&bytes, file_name)?),
        BookFormat::Markdown | BookFormat::MarkdownZip => Arc::new(markdown::open(bytes, file_name, format)?),
        BookFormat::Pdf => unreachable!("PDF bytes use the zero-copy owned/shared paths"),
    };
    Ok(source)
}

fn finish_open(
    format: BookFormat,
    source: Arc<dyn BookSource>,
    load_cover: bool,
) -> OpenedPublication {
    let source = typography::wrap(source);
    let cover_bytes = load_cover.then(|| {
        source.cover_candidates().into_iter().find_map(|href| {
            let resource = source.resource(&href).ok()?;
            cover::image_bytes(source.as_ref(), &resource)
        }).or_else(|| cover::page_thumbnail(source.as_ref()))
    }).flatten();
    OpenedPublication {
        format,
        source,
        cover_bytes,
    }
}

#[derive(Debug, Error)]
pub enum FormatError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("EPUB parsing failed: {0}")]
    Epub(String),
    #[error(transparent)]
    Publication(#[from] PublicationError),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error("不支持的电子书格式：{0}")]
    UnsupportedFormat(String),
    #[error("{format} 解析失败：{message}")]
    Conversion { format: BookFormat, message: String },
}

impl From<EpubError> for FormatError {
    fn from(error: EpubError) -> Self {
        Self::Epub(error.to_string())
    }
}

pub(crate) fn conversion_error(format: BookFormat, error: impl fmt::Display) -> FormatError {
    FormatError::Conversion {
        format,
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_every_supported_extension() {
        assert_eq!(
            BookFormat::from_file_name("book.EPUB"),
            Some(BookFormat::Epub)
        );
        assert_eq!(
            BookFormat::from_file_name("book.mobi"),
            Some(BookFormat::Mobi)
        );
        assert_eq!(
            BookFormat::from_file_name("book.azw"),
            Some(BookFormat::Azw)
        );
        assert_eq!(
            BookFormat::from_file_name("book.azw3"),
            Some(BookFormat::Azw3)
        );
        assert_eq!(
            BookFormat::from_file_name("book.fb2"),
            Some(BookFormat::Fb2)
        );
        assert_eq!(
            BookFormat::from_file_name("book.fbz"),
            Some(BookFormat::Fbz)
        );
        assert_eq!(
            BookFormat::from_file_name("book.fb2.zip"),
            Some(BookFormat::Fbz)
        );
        assert_eq!(
            BookFormat::from_file_name("book.cbz"),
            Some(BookFormat::Cbz)
        );
        assert_eq!(
            BookFormat::from_file_name("book.pdf"),
            Some(BookFormat::Pdf)
        );
        assert_eq!(
            BookFormat::from_file_name("book.CHM"),
            Some(BookFormat::Chm)
        );
        assert_eq!(BookFormat::from_file_name("book.TXT"), Some(BookFormat::Txt));
        assert_eq!(BookFormat::from_file_name("book.LIT"), Some(BookFormat::Lit));
    }
}
