use super::ReaderFontBlob;
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy)]
pub enum FontUsage {
    Reader,
    Ui,
    Pdf,
}

struct Backing {
    bytes: Arc<Vec<u8>>,
    id: AtomicU64,
}

impl AsRef<[u8]> for Backing {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

struct Entry {
    backing: Weak<Backing>,
    family: Option<String>,
    usage: FontUsage,
    bytes: usize,
}

static BACKINGS: LazyLock<Mutex<HashMap<u64, Entry>>> = LazyLock::new(Default::default);

impl Drop for Backing {
    fn drop(&mut self) {
        BACKINGS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id.load(Ordering::Relaxed));
    }
}

pub fn managed_font_blob(
    bytes: Arc<Vec<u8>>,
    family: Option<&str>,
    usage: FontUsage,
) -> ReaderFontBlob {
    let backing = Arc::new(Backing {
        bytes,
        id: AtomicU64::new(0),
    });
    let blob = ReaderFontBlob::new(backing.clone());
    let id = blob.id();
    backing.id.store(id, Ordering::Relaxed);
    BACKINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            id,
            Entry {
                backing: Arc::downgrade(&backing),
                family: family.map(str::to_owned),
                usage,
                bytes: backing.bytes.len(),
            },
        );
    blob
}

pub fn font_blob_family_override(id: u64) -> Option<String> {
    BACKINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&id)?
        .family
        .clone()
}

#[derive(Default)]
pub struct FontBackingStats {
    pub reader_count: usize,
    pub reader_bytes: usize,
    pub ui_bytes: usize,
    pub pdf_bytes: usize,
}

pub fn font_backing_stats() -> FontBackingStats {
    let entries = BACKINGS.lock().unwrap_or_else(|error| error.into_inner());
    let mut stats = FontBackingStats::default();
    for entry in entries
        .values()
        .filter(|entry| entry.backing.strong_count() > 0)
    {
        match entry.usage {
            FontUsage::Reader => {
                stats.reader_count += 1;
                stats.reader_bytes += entry.bytes;
            }
            FontUsage::Ui => stats.ui_bytes += entry.bytes,
            FontUsage::Pdf => stats.pdf_bytes += entry.bytes,
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_clones_release_bytes_and_alias_with_last_owner() {
        let bytes = Arc::new(vec![42; 17]);
        let weak = Arc::downgrade(&bytes);
        let font = managed_font_blob(bytes, Some("fixture"), FontUsage::Reader);
        let id = font.id();
        let worker = font.clone();
        drop(font);
        assert!(weak.upgrade().is_some());
        assert_eq!(font_blob_family_override(id).as_deref(), Some("fixture"));
        drop(worker);
        assert!(weak.upgrade().is_none());
        assert!(font_blob_family_override(id).is_none());
    }
}
