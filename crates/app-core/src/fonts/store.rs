use super::{
    Face, FontSet,
    catalog::{Asset, catalog},
};
use fontdb::{Database, Family, Query, Style, Weight};
use peniko::Blob;
use skrifa::raw::TableProvider;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

pub fn path(root: &Path, asset: &Asset) -> PathBuf {
    let filename = if asset.sha256.is_empty() {
        format!("{}.ttf", asset.id)
    } else {
        format!("{}-{}.ttf", asset.id, asset.sha256)
    };
    root.join(&catalog().version).join(filename)
}
pub fn validate(asset: &Asset, bytes: Vec<u8>, pinned: bool) -> Result<Face, String> {
    validate_for(asset, bytes, pinned, None, None)
}

fn validate_for(
    asset: &Asset,
    bytes: Vec<u8>,
    pinned: bool,
    family: Option<&str>,
    usage: Option<rebook_layout::FontUsage>,
) -> Result<Face, String> {
    if bytes.is_empty() || bytes.len() > 40 * 1024 * 1024 {
        return Err("字体文件大小无效 / Invalid font size".into());
    }
    if pinned && !asset.sha256.is_empty() && asset.size > 0 {
        crate::http::verify_sized_sha256(
            &bytes,
            asset.size as u64,
            40 * 1024 * 1024,
            &asset.sha256,
        )
        .map_err(|_| "字体校验失败 / Font checksum mismatch".to_owned())?;
    }
    let bytes = Arc::new(bytes);
    let mut db = Database::new();
    db.load_font_source(fontdb::Source::Binary(bytes.clone()));
    let id = db
        .query(&Query {
            families: &[Family::Name(&asset.family)],
            style: if asset.italic {
                Style::Italic
            } else {
                Style::Normal
            },
            weight: Weight::NORMAL,
            ..Query::default()
        })
        .or_else(|| {
            (!asset.preload)
                .then(|| db.faces().next().map(|face| face.id))
                .flatten()
        })
        .ok_or("字体名称无效 / Unexpected font family")?;
    if db
        .face(id)
        .is_none_or(|face| (face.style == Style::Italic) != asset.italic)
    {
        return Err("字体样式无效 / Unexpected font style".into());
    }
    db.with_face_data(id, |data, index| {
        let font =
            skrifa::FontRef::from_index(data, index).map_err(|_| "无法解析字体 / Invalid font")?;
        if font.maxp().map_or(true, |maxp| maxp.num_glyphs() == 0)
            || font.table_data(skrifa::Tag::new(b"glyf")).is_none()
                && font.table_data(skrifa::Tag::new(b"CFF ")).is_none()
                && font.table_data(skrifa::Tag::new(b"CFF2")).is_none()
        {
            return Err("字体没有可用轮廓 / Font outlines unavailable".into());
        }
        Ok(Face {
            data: if let Some(usage) = usage {
                rebook_layout::managed_font_blob(bytes.clone(), family, usage)
            } else {
                Blob::new(bytes.clone())
            },
            index,
        })
    })
    .ok_or("字体数据无效 / Invalid font data")?
}
type FileStamp = (u64, SystemTime);
static INVALID: LazyLock<Mutex<HashMap<PathBuf, FileStamp>>> = LazyLock::new(Default::default);

fn cache_stamp(path: &Path, asset: &Asset) -> Option<FileStamp> {
    let file = fs::metadata(path).ok()?;
    let len = file.len();
    if !file.is_file()
        || len == 0
        || len > 40 * 1024 * 1024
        || asset.size > 0 && len != asset.size as u64
    {
        return None;
    }
    let stamp = (len, file.modified().ok()?);
    let invalid = INVALID.lock().unwrap_or_else(|error| error.into_inner());
    (invalid.get(path) != Some(&stamp)).then_some(stamp)
}

pub fn cached(root: &Path, asset: &Asset) -> bool {
    cache_stamp(&path(root, asset), asset).is_some()
}

pub fn scan(root: &Path) -> Vec<bool> {
    catalog()
        .fonts
        .iter()
        .map(|asset| cached(root, asset))
        .collect()
}

pub fn load_cached(root: &Path, asset: &Asset) -> Option<Face> {
    load_cached_for(root, asset, rebook_layout::FontUsage::Reader)
}

pub fn load_cached_for(
    root: &Path,
    asset: &Asset,
    usage: rebook_layout::FontUsage,
) -> Option<Face> {
    let path = path(root, asset);
    let stamp = cache_stamp(&path, asset)?;
    let (data, index) = rebook_layout::shared_font_file(&path, Some(&asset.family), || {
        let bytes = fs::read(&path).ok()?;
        match validate_for(asset, bytes, true, Some(&asset.family), Some(usage)) {
            Ok(face) => Some((face.data, face.index)),
            Err(_) => {
                // Allow a concurrent replacement with a different stamp.
                INVALID.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), stamp);
                None
            }
        }
    })?;
    Some(Face { data, index })
}

pub fn write_licenses(root: &Path) {
    let _ = crate::persistence::write_bytes_atomic(
        &root.join("OFL-1.1.txt"),
        include_bytes!("../../../../assets/fonts/OFL-1.1.txt"),
    );
    let _ = crate::persistence::write_bytes_atomic(
        &root.join("README.md"),
        include_bytes!("../../../../assets/fonts/README.md"),
    );
}

pub fn load_selected(root: &Path, indices: impl IntoIterator<Item = usize>) -> FontSet {
    let mut set = FontSet::default();
    for index in indices {
        let Some(asset) = catalog().fonts.get(index) else {
            continue;
        };
        if set.faces[index].is_none() {
            set.faces[index] = load_cached(root, asset);
        }
        // A compatible installed face remains available through layout's system collection.
    }
    set
}
pub fn save(root: &Path, asset: &Asset, bytes: Vec<u8>) -> Result<Face, String> {
    // Invalid downloads never replace a usable file. AtomicFile also provides
    // unique temporary files when two Torto processes download concurrently.
    let face = validate(asset, bytes, true)?;
    let path = path(root, asset);
    crate::persistence::write_bytes_atomic(&path, face.data.as_ref())
        .map_err(|error| error.to_string())?;
    INVALID
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&path);
    Ok(face)
}
