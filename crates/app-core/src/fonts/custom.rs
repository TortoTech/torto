//! Metadata for managed imports. Legacy files are indexed once, on a worker.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

#[derive(Clone, Copy)]
pub enum Alias {
    Desktop,
    Mobile,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomFont {
    pub id: String,
    pub family: String,
    pub display_name: String,
    pub file_name: String,
    pub is_cjk: bool,
    stored_name: String,
    size: u64,
    modified: u128,
}

fn stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((
        meta.len(),
        meta.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos(),
    ))
}

fn hash(bytes: &[u8], alias: Alias) -> String {
    match alias {
        Alias::Desktop => {
            Sha256::digest(bytes)[..8]
                .iter()
                .fold(String::new(), |mut result, byte| {
                    let _ = write!(result, "{byte:02x}");
                    result
                })
        }
        Alias::Mobile => blake3::hash(bytes).to_hex()[..16].to_owned(),
    }
}

fn index_path(path: &Path) -> Option<PathBuf> {
    Some(path.with_file_name(format!("{}.metadata-v1.json", path.file_name()?.to_str()?)))
}

fn inspect(
    root: &Path,
    path: &Path,
    alias: Alias,
    original_name: Option<&str>,
) -> Option<CustomFont> {
    let (size, modified) = stamp(path)?;
    let stored_name = path.file_name()?.to_str()?.to_owned();
    let index = index_path(path)?;
    let bytes = fs::read(path).ok()?;
    let (family, display_name, is_cjk) = rebook_layout::inspect_font_bytes(&bytes)?;
    if stamp(path)? != (size, modified) {
        return None;
    }
    let hash = hash(&bytes, alias);
    let file_name = original_name.map(str::to_owned).unwrap_or_else(|| {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("custom-font");
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("ttf");
        format!(
            "{}.{ext}",
            stem.strip_suffix(&format!("-{hash}")).unwrap_or(stem)
        )
    });
    let record = CustomFont {
        id: format!("torto-import-{hash}"),
        family,
        display_name,
        file_name,
        is_cjk,
        stored_name,
        size,
        modified,
    };
    debug_assert_eq!(path.parent(), Some(root));
    let _ = crate::persistence::write_json_atomic(&index, &record);
    Some(record)
}

pub fn scan(root: &Path, alias: Alias) -> Vec<CustomFont> {
    let root = root.join("custom");
    let mut fonts = Vec::new();
    for file in fs::read_dir(&root).into_iter().flatten().flatten() {
        let path = file.path();
        let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        if !matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc") {
            continue;
        }
        let Some((size, modified)) = stamp(&path) else {
            continue;
        };
        let font = index_path(&path)
            .and_then(|index| fs::read(index).ok())
            .and_then(|json| serde_json::from_slice::<CustomFont>(&json).ok())
            .filter(|font| {
                path.file_name().and_then(|name| name.to_str()) == Some(&font.stored_name)
                    && (font.size, font.modified) == (size, modified)
            })
            .or_else(|| inspect(&root, &path, alias, None));
        if let Some(font) = font {
            fonts.push(font);
        }
    }
    fonts.sort_by_cached_key(|font| (font.display_name.to_lowercase(), font.stored_name.clone()));
    let mut seen = std::collections::HashSet::new();
    fonts.retain(|font| seen.insert(font.id.clone()));
    fonts
}

pub fn import(root: &Path, path: &Path, alias: Alias) -> Result<CustomFont, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let (family, display_name, is_cjk) =
        rebook_layout::inspect_font_bytes(&bytes).ok_or("Invalid or unsupported font file")?;
    let hash = hash(&bytes, alias);
    let suffix = format!("-{hash}");
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("custom-font.ttf");
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("custom-font");
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc"))
        .unwrap_or("ttf");
    let stored_name = format!(
        "{}{suffix}.{ext}",
        stem.strip_suffix(&suffix).unwrap_or(stem)
    );
    let path = root.join("custom").join(&stored_name);
    crate::persistence::write_bytes_atomic(&path, &bytes).map_err(|e| e.to_string())?;
    let (size, modified) = stamp(&path).ok_or("Imported font disappeared")?;
    let font = CustomFont {
        id: format!("torto-import-{hash}"),
        family,
        display_name,
        file_name: file_name.to_owned(),
        is_cjk,
        stored_name,
        size,
        modified,
    };
    let index = index_path(&path).ok_or("Invalid font filename")?;
    crate::persistence::write_json_atomic(&index, &font).map_err(|e| e.to_string())?;
    Ok(font)
}

pub fn load(root: &Path, font: &CustomFont) -> Option<peniko::Blob<u8>> {
    let path = root.join("custom").join(&font.stored_name);
    if stamp(&path)? != (font.size, font.modified) {
        return None;
    }
    let (blob, _) = rebook_layout::shared_font_file(&path, Some(&font.id), || {
        let bytes = fs::read(&path).ok()?;
        let data = rebook_layout::managed_font_blob(
            Arc::new(bytes), Some(&font.id), rebook_layout::FontUsage::Reader,
        );
        Some((data, 0))
    })?;
    (stamp(&path)? == (font.size, font.modified)).then_some(blob)
}
