use super::*;
use crate::{kf8::indexed::Plan, source::DirectBookSource};

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

// Import can be staged in a temporary directory, while the reader's IR cache
// lives outside the library. Key the shared, disposable index by managed ID.
pub(super) fn kindle_location(library: &Path, id: &str, format: BookFormat) -> (PathBuf, PathBuf) {
    let root = library.join("kindle-index");
    let path = root
        .join(version_directory())
        .join(format!("{id}.{}.bin", format.storage_extension()));
    (root, path)
}

/// Reuse the library's immutable import snapshot for both cover extraction
/// and persistence, including when the external file is moved or replaced.
pub fn open_kindle_for_import(
    name: &str,
    format: BookFormat,
    bytes: Arc<Vec<u8>>,
    id: &str,
    library: &Path,
) -> Result<OpenedPublication, FormatError> {
    if !valid_id(id)
        || !matches!(
            format,
            BookFormat::Mobi | BookFormat::Azw | BookFormat::Azw3
        )
    {
        return Err(invalid().into());
    }
    let storage = Storage::Import(Arc::clone(&bytes));
    let (root, file) = kindle_location(library, id, format);
    let source = build_kindle(
        &bytes,
        name,
        format,
        Some(id),
        &storage,
        blake3::hash(&bytes).as_bytes(),
        &root,
        &file,
    )?;
    Ok(crate::finish_open(format, Arc::new(source), true))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_kindle(
    bytes: &[u8],
    name: &str,
    format: BookFormat,
    id: Option<&str>,
    storage: &Storage,
    digest: &[u8; 32],
    root: &Path,
    file: &Path,
) -> Result<DirectBookSource, FormatError> {
    let mut plan = Plan::default();
    let mut source = crate::mobi::open_with_index(bytes, name, format, Some(&mut plan), id)?;
    // Legacy MOBI6 has no KF8 skeleton/fragment tables.
    if plan.decoded.is_empty() {
        return Ok(source);
    }
    // Publish before returning so an immediate open can reuse the import.
    // Failure (including the bounded entry limit) only disables persistence.
    if write(file, digest, &(&source, &plan, source.navigation())).is_ok() {
        prune(root);
    }
    let backend = plan
        .bind(storage.clone(), format, source.book().sections.len())
        .ok_or_else(invalid)?;
    source.bind_kindle(backend, None);
    Ok(source)
}

pub(super) fn restore_kindle(
    path: &Path,
    digest: &[u8; 32],
    known_id: Option<&str>,
    format: BookFormat,
    storage: &Storage,
) -> Option<DirectBookSource> {
    let (mut source, plan, navigation): (DirectBookSource, Plan, Vec<PublicationUrl>) =
        read(path, digest).ok()?;
    if known_id.is_some_and(|id| source.book().id.as_str() != id) {
        return None;
    }
    source.bind_kindle(
        plan.bind(storage.clone(), format, source.book().sections.len())?,
        Some(navigation),
    );
    Some(source)
}
