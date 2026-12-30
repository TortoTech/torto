//! Import an exploded EPUB once, without modifying its source or buffering its images.
use super::EpubLimits;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Treat a package as one book even when encountered by a recursive folder scan.
pub fn is_epub_directory(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("epub"))
        && path.join("META-INF/container.xml").is_file()
}

fn check(condition: bool) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid EPUB directory or resource limit exceeded",
        ))
    }
}

/// The caller owns the private staging file and validates it with the regular EPUB parser.
pub fn pack_epub_directory(
    root: &Path,
    output: &mut File,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    let limits = EpubLimits::default();
    let active = || {
        if cancelled() {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check(root.symlink_metadata()?.is_dir() && is_epub_directory(root))?;
    let mut pending = vec![root.to_owned()];
    let mut files = Vec::new();
    let mut total = 0;
    let mut visited = 0;
    while let Some(dir) = pending.pop() {
        active()?;
        for entry in fs::read_dir(dir)? {
            active()?;
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(io::Error::other)?;
            let name = entry.file_name();
            if name == ".DS_Store" || name == "__MACOSX" || name.to_string_lossy().starts_with("._")
            {
                continue;
            }
            if relative == Path::new("iTunesMetadata.plist")
                || relative == Path::new("iTunesMetadata-original.plist")
            {
                continue;
            }
            visited += 1;
            check(visited <= limits.entries * 2 && relative.components().count() <= 128)?;
            let meta = path.symlink_metadata()?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                check(meta.file_attributes() & 0x400 == 0)?;
            }
            if meta.is_dir() {
                pending.push(path);
                continue;
            }
            check(meta.is_file() && meta.len() <= limits.entry_bytes)?;
            total += meta.len();
            check(total <= limits.total_uncompressed_bytes)?;
            if relative == Path::new("mimetype") {
                check(
                    meta.len() <= 64 && fs::read_to_string(&path)?.trim() == "application/epub+zip",
                )?;
                continue;
            }
            let name = relative
                .to_str()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            check(!name.contains('\\') && files.len() + 1 < limits.entries)?;
            files.push((name, path, meta.len()));
        }
    }
    // Torto IDs hash the final archive, so neither mtimes nor enumeration order may affect it.
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let options = SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::default())
        .compression_method(CompressionMethod::Stored);
    let mut writer = ZipWriter::new(BufWriter::with_capacity(128 * 1024, output));
    writer.start_file("mimetype", options)?;
    writer.write_all(b"application/epub+zip")?;
    let mut buffer = vec![0; 128 * 1024];
    for (name, path, mut left) in files {
        active()?;
        let text = matches!(
            path.extension().and_then(|v| v.to_str()),
            Some("xml" | "opf" | "ncx" | "xhtml" | "html" | "css" | "svg")
        );
        writer.start_file(
            name,
            if text {
                options.compression_method(CompressionMethod::Deflated)
            } else {
                options
            },
        )?;
        let mut file = File::open(path)?;
        while left > 0 {
            active()?;
            let n = buffer.len().min(left as usize);
            file.read_exact(&mut buffer[..n])?;
            writer.write_all(&buffer[..n])?;
            left -= n as u64;
        }
        check(file.read(&mut buffer[..1])? == 0)?;
    }
    let mut out = writer.finish()?;
    out.flush()?;
    check(out.get_ref().metadata()?.len() <= limits.archive_bytes)?;
    out.get_ref().sync_all()
}
