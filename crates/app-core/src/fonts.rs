//! Downloaded reading fonts. Production builds contain no reading font binaries.
//! Workers own discovery, I/O and validation; UI adopts immutable snapshots.
use peniko::Blob;
use std::sync::{Arc, OnceLock};

pub mod catalog;
pub mod download;
pub mod custom;
pub mod service;
pub mod store;

#[derive(Clone)]
pub struct Face {
    pub data: Blob<u8>,
    pub index: u32,
}

#[derive(Clone)]
pub struct FontSet {
    pub faces: Vec<Option<Face>>,
}

impl Default for FontSet {
    fn default() -> Self {
        Self {
            faces: vec![None; catalog::catalog().fonts.len()],
        }
    }
}

impl FontSet {
    pub fn reader_fonts(&self) -> Arc<[Blob<u8>]> {
        self.faces.iter().flatten().map(|face| face.data.clone()).collect()
    }
}

pub fn selected_fonts(
    root: &std::path::Path,
    typography: &rebook_layout::ReaderTypography,
    writing_system: rebook_publication::WritingSystem,
    custom: &[custom::CustomFont],
) -> Arc<[Blob<u8>]> {
    let mut typography = typography.clone();
    typography.normalize();
    let families = typography.selected_families(writing_system);
    let indices = catalog::catalog().fonts.iter().enumerate()
        .filter(|(_, asset)| families.iter().any(|family| asset.family.eq_ignore_ascii_case(family)))
        .map(|(index, _)| index);
    let set = store::load_selected(root, indices);
    let mut blobs: Vec<_> = set.faces.into_iter().flatten().map(|face| face.data).collect();
    for font in custom.iter().filter(|font| families.contains(&font.id.as_str())) {
        if let Some(blob) = custom::load(root, font) {
            blobs.push(blob);
        }
    }
    blobs.into()
}

/// A background download can make a previously unavailable selected face usable.
pub fn has_unloaded_cached_fonts(
    root: &std::path::Path, typography: &rebook_layout::ReaderTypography,
    writing_system: rebook_publication::WritingSystem, current: &[Blob<u8>],
) -> bool {
    typography.selected_families(writing_system).into_iter().any(|family| {
        let cached = catalog::catalog().fonts.iter()
            .filter(|asset| asset.family.eq_ignore_ascii_case(family) && store::cached(root, asset))
            .count();
        cached > 0 && current.iter().filter(|font| {
            rebook_layout::managed_font_family(font.id()).is_some_and(|name| name.eq_ignore_ascii_case(family))
        }).count() < cached
    })
}

pub fn configure_pdf_fallback(root: std::path::PathBuf) {
    rebook_formats::set_pdf_cjk_fallback_provider(move || {
        let asset = catalog::catalog().fonts.iter().find(|asset| asset.id == "lxgw-wenkai-gb-screen")?;
        let face = store::load_cached_for(&root, asset, rebook_layout::FontUsage::Pdf)?;
        Some((face.data, face.index))
    });
}

#[cfg(test)]
mod tests;

// Deterministic, offline regression fixtures, linked only into the test binary.
#[cfg(test)]
pub fn embedded_reader_fonts() -> Arc<[Blob<u8>]> {
    [
        include_bytes!("../../../assets/fonts/LXGWWenKaiGBScreen.ttf").as_slice(),
        include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf").as_slice(),
        include_bytes!("../../../assets/fonts/Literata-Italic-opsz-wght.ttf").as_slice(),
    ]
    .map(|data| Blob::new(Arc::new(data)))
    .into()
}

/// Reuse a system font file in platform widgets without copying a font binary.
pub fn system_font_file(family: &str) -> Option<(std::path::PathBuf, u32)> {
    static DATABASE: OnceLock<fontdb::Database> = OnceLock::new();
    let database = DATABASE.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db
    });
    let families = [if family == "monospace" {
        fontdb::Family::Monospace
    } else {
        fontdb::Family::Name(family)
    }];
    let id = database.query(&fontdb::Query {
        families: &families,
        ..Default::default()
    })?;
    let face = database.face(id)?;
    match &face.source {
        fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
            Some((path.clone(), face.index))
        }
        fontdb::Source::Binary(_) => None,
    }
}
