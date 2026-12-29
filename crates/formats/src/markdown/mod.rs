//! Single-document Markdown. Parse references once across chapter boundaries,
//! then feed bounded HTML sections into the same reader pipeline as EPUB.
mod assets;
mod render;
#[cfg(test)]
mod tests;

pub(crate) use assets::Archive;
pub use assets::{markdown_image_paths, read_markdown_for_import};
use std::{path::Path, sync::Arc};

use pulldown_cmark::{Options, Parser};
use rebook_publication::Metadata;
use sha2::{Digest, Sha256};

use crate::source::{DirectBookSource, SourceBook};
use crate::{BookFormat, FormatError, conversion_error, txt};

const MAX_TEXT: u64 = 32 * 1024 * 1024;

fn error(message: &str) -> FormatError {
    conversion_error(BookFormat::Markdown, message)
}

fn decode(bytes: &[u8]) -> Result<String, FormatError> {
    if bytes.len() as u64 > MAX_TEXT {
        return Err(error("Markdown 文件超过 32 MB"));
    }
    txt::decode(bytes)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| error("文档为空或无法识别文本编码"))
}

fn parser(text: &str) -> Parser<'_> {
    Parser::new_ext(
        text,
        Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM,
    )
}

#[derive(Default)]
struct FrontMatter {
    metadata: Metadata,
    cover: Option<String>,
}

// Only consume a bounded leading mapping. Ordinary thematic breaks are
// Markdown, and complex YAML tags, anchors and object construction are unused.
fn frontmatter(text: &str) -> (FrontMatter, &str) {
    fn scalar(s: &str) -> &str {
        let s = s.trim();
        for q in ['"', '\''] {
            if let Some(v) = s.strip_prefix(q).and_then(|v| v.strip_suffix(q)) {
                return v;
            }
        }
        s
    }
    let fallback = || (FrontMatter::default(), text);
    let mut lines = text.split_inclusive('\n');
    if !matches!(lines.next(), Some(line) if line.trim_end() == "---") {
        return fallback();
    }
    let mut info = FrontMatter::default();
    let mut offset = text.find('\n').map_or(text.len(), |i| i + 1);
    let mut last_key = "";
    let mut mapping = false;
    for line in lines {
        offset += line.len();
        if offset > 64 * 1024 {
            break;
        }
        if matches!(line.trim_end(), "---" | "...") && mapping {
            return (info, &text[offset..]);
        }
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, val) = if let Some(val) = line.strip_prefix("- ") {
            (last_key, val)
        } else if let Some((key, val)) = line.split_once(':') {
            last_key = key.trim();
            mapping = true;
            (last_key, val.trim())
        } else {
            return fallback();
        };
        if val.is_empty() {
            continue;
        }
        let v = scalar(val).to_owned();
        let meta = &mut info.metadata;
        match key {
            "title" => meta.title = v,
            "author" | "authors" | "lang" | "language" | "tags" => {
                let target = match key {
                    "lang" | "language" => &mut meta.languages,
                    "tags" => &mut meta.details.subjects,
                    _ => &mut meta.authors,
                };
                if let Some(list) = val.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                    target.extend(
                        list.split(',')
                            .map(scalar)
                            .filter(|v| !v.is_empty())
                            .map(str::to_owned),
                    );
                } else {
                    target.push(v);
                }
            }
            "cover" | "cover-image" => info.cover = Some(v),
            "isbn" | "identifier" => meta.details.identifiers.push(v),
            "date" => meta.details.published = Some(v),
            "description" => meta.details.description = Some(v),
            "publisher" => meta.details.publisher = Some(v),
            _ => {}
        }
    }
    fallback()
}

pub(super) fn metadata_only(bytes: Vec<u8>, format: BookFormat) -> Result<Metadata, FormatError> {
    let text = if format == BookFormat::MarkdownZip {
        Archive::open(bytes.into())?.1
    } else {
        decode(&bytes)?
    };
    Ok(frontmatter(&text).0.metadata)
}

pub(crate) fn open(
    bytes: Arc<[u8]>,
    file_name: &str,
    format: BookFormat,
) -> Result<DirectBookSource, FormatError> {
    let id = format!("{:x}", Sha256::digest(&bytes));
    let (archive, text) = if format == BookFormat::MarkdownZip {
        let (zip, text) = Archive::open(bytes)?;
        (Some(Box::new(zip)), text)
    } else {
        (None, decode(&bytes)?)
    };
    let (
        FrontMatter {
            mut metadata,
            cover,
        },
        body,
    ) = frontmatter(&text);
    if metadata.languages.is_empty() {
        metadata
            .languages
            .extend(txt::text_language(body).map(str::to_owned));
    }
    let fallback = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Markdown");
    let mut book = SourceBook {
        id,
        metadata,
        sections: vec![],
        table_of_contents: vec![],
        resources: vec![],
        cover_path: None,
    };
    render::build(
        &mut book,
        body,
        archive.as_deref(),
        cover.as_deref(),
        fallback,
    )?;
    let mut source = DirectBookSource::open(book, format)?;
    source.markdown_archive = archive;
    Ok(source)
}
