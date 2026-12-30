//! An explicitly chosen feedback attachment. Do not open the book: the
//! failure to parse it may be exactly what the user wants to report.
use base64::{Engine, engine::general_purpose::STANDARD};
use rebook_formats::BookFormat;
use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path, sync::Arc};

pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const EXTENSIONS: &[&str] = &[
    "epub", "mobi", "azw", "azw3", "fb2", "fbz", "fb2.zip", "cbz", "chm", "lit", "txt", "md", "markdown", "mdz", "zip", "pdf",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ebook {
    pub format: String,
    // Sharing the immutable encoded bytes keeps draft snapshots cheap.
    data: Arc<str>,
}

impl Ebook {
    pub fn read(path: &Path, name: &str) -> Result<Self, String> {
        let format = BookFormat::from_file_name(name).ok_or("ebook")?;
        let file = std::fs::File::open(path).map_err(|_| "ebook")?;
        let metadata = file.metadata().map_err(|_| "ebook")?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
            return Err("ebook".into());
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "ebook")?;
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err("ebook".into());
        }
        Ok(Self {
            format: format.storage_extension().into(),
            data: STANDARD.encode(bytes).into(),
        })
    }

    pub fn label(&self) -> String {
        let size =
            self.data.len() / 4 * 3 - self.data.bytes().rev().take_while(|c| *c == b'=').count();
        format!(
            "{} · {} KiB",
            self.format.to_ascii_uppercase(),
            size.div_ceil(1024)
        )
    }

    pub(super) fn valid(&self) -> bool {
        EXTENSIONS.contains(&self.format.as_str())
            && !self.data.is_empty()
            && self.data.len() <= MAX_BYTES.div_ceil(3) * 4
            && STANDARD
                .decode(&*self.data)
                .is_ok_and(|data| data.len() <= MAX_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_books_are_allowed_but_names_paths_and_other_files_are_not_sent() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, b"damaged").unwrap();
        let book = Ebook::read(file.path(), "private title.AZW3").unwrap();
        assert_eq!(book.format, "azw3");
        assert!(book.valid());
        assert!(!serde_json::to_string(&book).unwrap().contains("private"));
        assert_eq!(STANDARD.decode(&*book.data).unwrap(), b"damaged");
        assert!(Ebook::read(file.path(), "book.epub.exe").is_err());
        file.as_file().set_len(MAX_BYTES as u64 + 1).unwrap();
        assert!(Ebook::read(file.path(), "too-large.pdf").is_err());
        file.as_file().set_len(0).unwrap();
        assert!(Ebook::read(file.path(), "empty.epub").is_err());
    }
}
