use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;

use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Tag};
use rebook_publication::{PublicationError, PublicationUrl, Resource};
use zip::{ZipArchive, ZipReadOptions, ZipWriter, write::SimpleFileOptions};

use super::{MAX_TEXT, decode, error, frontmatter, parser, render};
use crate::html_context::{HEADER_STEPS, decode_dimensions};
use crate::{BookFormat, FormatError};

const MAX_ENTRIES: usize = 10_000;
pub(super) const MAX_IMAGE: u64 = 32 * 1024 * 1024;
pub(super) const MAX_TOTAL: u64 = 256 * 1024 * 1024;

fn image_type(path: &str) -> Option<(&'static str, &'static str)> {
    match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => Some(("png", "image/png")),
        "jpg" | "jpeg" => Some(("jpg", "image/jpeg")),
        "gif" => Some(("gif", "image/gif")),
        "webp" => Some(("webp", "image/webp")),
        "bmp" => Some(("bmp", "image/bmp")),
        "svg" => Some(("svg", "image/svg+xml")),
        _ => None,
    }
}

fn clean_path(path: &str) -> Option<String> {
    if path.len() > 4096 || path.contains(['\\', ':']) || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part == "." {
            continue;
        }
        if part.is_empty()
            || part.starts_with('.')
            || part.ends_with([' ', '.'])
            || parts.len() >= 64
        {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

pub(super) fn image_path(url: &str) -> Option<String> {
    let path = url.split(['#', '?']).next()?;
    if path.len() > 12288 {
        return None;
    }
    let path = clean_path(&percent_decode_str(path).decode_utf8().ok()?)?;
    image_type(&path)?;
    Some(path)
}

/// Only explicit image references are eligible for import. Also used by mobile
/// providers, which must copy selected siblings into a temporary directory.
pub fn markdown_image_paths(bytes: &[u8]) -> Result<Vec<String>, FormatError> {
    let text = decode(bytes)?;
    let (meta, body) = frontmatter(&text);
    let mut paths = BTreeSet::new();
    let mut add = |url: &str| {
        if let Some(path) = image_path(url) {
            paths.insert(path);
        }
    };
    if let Some(cover) = meta.cover {
        add(&cover);
    }
    for event in parser(body) {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => add(&dest_url),
            Event::Html(html) | Event::InlineHtml(html) => {
                render::sanitize(&html, |src, _| {
                    add(src);
                    String::new()
                });
            }
            _ => {}
        }
    }
    if paths.len() >= MAX_ENTRIES {
        return Err(error("图片数量过多"));
    }
    Ok(paths.into_iter().collect())
}

fn local_image(root: &Path, relative: &str) -> Option<fs::File> {
    let mut path = root.to_owned();
    for part in relative.split('/') {
        path.push(part);
        if path.symlink_metadata().ok()?.is_symlink() {
            return None;
        }
    }
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE || !path.canonicalize().ok()?.starts_with(root) {
        return None;
    }
    fs::File::open(path).ok()
}

/// Bound allocations before reading a user-selected document or ZIP. Managed
/// copies and remote downloads never search the surrounding filesystem.
pub fn read_markdown_for_import(
    path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<u8>, FormatError> {
    let file = fs::File::open(path)?;
    let archive = path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("mdz"));
    let max = if archive { 320 * 1024 * 1024 } else { MAX_TEXT };
    let len = file.metadata()?.len();
    let too_large = || {
        error(if archive {
            "Markdown 压缩包超过 320 MB"
        } else {
            "Markdown 文件超过 32 MB"
        })
    };
    if len > max {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(too_large());
    }
    if archive || bytes.starts_with(b"PK\x03\x04") {
        return Ok(bytes);
    }
    Ok(pack_markdown(path, &bytes, cancelled)?.unwrap_or(bytes))
}

/// Package only documents with usable sidecars. Stable order, names and
/// timestamps make the library identity independent of the source directory.
fn pack_markdown(
    path: &Path,
    bytes: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<Option<Vec<u8>>, FormatError> {
    let paths = markdown_image_paths(bytes)?;
    if paths.is_empty() {
        return Ok(None);
    }
    let Some(root) = path
        .canonicalize()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
    else {
        return Ok(None);
    };
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::default())
        .compression_method(zip::CompressionMethod::Stored);
    let mut total = 0;
    for relative in paths {
        if cancelled() {
            return Err(error("导入已取消"));
        }
        let Some(mut file) = local_image(&root, &relative) else {
            continue;
        };
        let mut image = Vec::new();
        if (&mut file)
            .take(MAX_IMAGE + 1)
            .read_to_end(&mut image)
            .is_err()
            || image.is_empty()
            || image.len() as u64 > MAX_IMAGE
        {
            continue;
        }
        if total == 0 {
            zip.start_file("document.md", options)?;
            zip.write_all(bytes)?;
        }
        total += image.len() as u64;
        if total > MAX_TOTAL {
            return Err(error("图片总大小超过 256 MB"));
        }
        zip.start_file(relative, options)?;
        zip.write_all(&image)?;
    }
    if total == 0 {
        return Ok(None);
    }
    Ok(Some(zip.finish()?.into_inner()))
}

type Zip = ZipArchive<Cursor<Arc<[u8]>>>;

pub(crate) struct Archive {
    zip: Zip,
    paths: HashMap<String, String>,
    images: HashMap<String, (usize, &'static str)>,
}

fn options() -> ZipReadOptions<'static> {
    ZipReadOptions::new().enforce_header_consistency(true)
}

impl Archive {
    pub(super) fn open(bytes: Arc<[u8]>) -> Result<(Self, String), FormatError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes))?;
        if zip.len() > MAX_ENTRIES {
            return Err(error("压缩包内文件过多"));
        }
        let mut document = None;
        let mut files = Vec::new();
        for i in 0..zip.len() {
            let file = zip.by_index_with_options(i, options())?;
            if file.is_dir() || file.is_symlink() {
                continue;
            }
            let Some(name) = clean_path(&file.name()?) else {
                continue;
            };
            if name.starts_with("__MACOSX/") {
                continue;
            }
            if BookFormat::from_file_name(&name) == Some(BookFormat::Markdown) {
                if document.is_some() {
                    return Err(error("压缩包仅支持一份 Markdown 文档"));
                }
                if file.size() > MAX_TEXT {
                    return Err(error("Markdown 文件过大"));
                }
                document = Some((name, i));
            } else if let Some((ext, mime)) = image_type(&name)
                && file.size() <= MAX_IMAGE
            {
                files.push((name, i, ext, mime, file.size()));
            }
        }
        let (name, index) = document.ok_or_else(|| error("压缩包内没有 Markdown 文档"))?;
        let base = name
            .rsplit_once('/')
            .map_or("", |(dir, _)| &name[..dir.len() + 1]);
        let mut paths = HashMap::new();
        let mut images = HashMap::new();
        let mut total = 0;
        for (name, i, ext, mime, size) in files {
            let Some(relative) = name.strip_prefix(base) else {
                continue;
            };
            total += size;
            if total > MAX_TOTAL {
                return Err(error("图片总大小超过 256 MB"));
            }
            let path = format!("Text/image-{i}.{ext}");
            if paths.insert(relative.to_owned(), path.clone()).is_some() {
                return Err(error("压缩包内图片路径重复"));
            }
            images.insert(path, (i, mime));
        }
        let mut data = Vec::new();
        zip.by_index_with_options(index, options())?
            .take(MAX_TEXT + 1)
            .read_to_end(&mut data)?;
        let text = decode(&data)?;
        Ok((Self { zip, paths, images }, text))
    }

    pub(super) fn resolve(&self, path: &str) -> Option<String> {
        self.paths.get(&image_path(path)?).cloned()
    }

    pub(crate) fn is_svg(&self, href: &PublicationUrl) -> bool {
        self.images
            .get(href.path())
            .is_some_and(|(_, mime)| *mime == "image/svg+xml")
    }

    pub(crate) fn dimensions(&self, href: &PublicationUrl) -> Option<[u32; 2]> {
        let (index, _) = self.images.get(href.path())?;
        let mut zip = self.zip.clone();
        let mut entry = zip.by_index_with_options(*index, options()).ok()?;
        let mut buf = Vec::new();
        for end in HEADER_STEPS {
            (&mut entry)
                .take((end - buf.len()) as u64)
                .read_to_end(&mut buf)
                .ok()?;
            if let Some(size) = decode_dimensions(&buf) {
                return Some(size);
            }
            if buf.len() < end {
                break;
            }
        }
        None
    }

    pub(crate) fn image(
        &self,
        href: &PublicationUrl,
    ) -> Option<Result<Resource, PublicationError>> {
        let &(index, mime) = self.images.get(href.path())?;
        let mut zip = self.zip.clone();
        Some((|| {
            let mut data = Vec::new();
            zip.by_index_with_options(index, options())
                .map_err(|e| PublicationError::InvalidPublication(e.to_string()))?
                .take(MAX_IMAGE + 1)
                .read_to_end(&mut data)
                .map_err(|e| PublicationError::InvalidPublication(e.to_string()))?;
            if data.len() as u64 > MAX_IMAGE {
                return Err(PublicationError::ResourceLimit(href.to_string()));
            }
            Ok(Resource {
                href: href.resource_url(),
                media_type: mime.into(),
                bytes: data.into(),
            })
        })())
    }
}
