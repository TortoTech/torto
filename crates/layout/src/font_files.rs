//! File-backed font data shared by simultaneously live readers and UI contexts.
//! Called by background font loaders only. A cache miss serializes just that file.
use super::ReaderFontBlob;
use peniko::WeakBlob;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    path: PathBuf,
    family: Option<String>,
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
}

impl Key {
    fn new(path: &Path, family: Option<&str>) -> Option<Self> {
        let meta = path.metadata().ok()?;
        Some(Self {
            path: path.to_owned(),
            family: family.map(str::to_owned),
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&meta),
        })
    }
}

type Slot = Arc<Mutex<Option<(WeakBlob<u8>, u32)>>>;
static FILES: LazyLock<Mutex<HashMap<Key, Slot>>> = LazyLock::new(Default::default);

/// Reuse the immutable bytes and face index of the same validated file revision.
/// The family alias belongs to the blob. Different aliases must not be conflated.
/// The first loader accounts for the backing once, even across PDF/reader uses.
pub fn shared_font_file(
    path: &Path,
    family: Option<&str>,
    load: impl FnOnce() -> Option<(ReaderFontBlob, u32)>,
) -> Option<(ReaderFontBlob, u32)> {
    let Some(key) = Key::new(path, family) else {
        return load();
    };
    let slot = {
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        if files.len() >= 64 && !files.contains_key(&key) {
            files.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot
                        .try_lock()
                        .is_ok_and(|v| v.as_ref().is_some_and(|(blob, _)| blob.upgrade().is_some()))
            });
        }
        files.entry(key.clone()).or_default().clone()
    };
    let mut entry = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((weak, index)) = entry.as_ref()
        && let Some(blob) = weak.upgrade()
    {
        return Some((blob, *index));
    }
    let (blob, index) = load()?;
    if Key::new(path, family).as_ref() == Some(&key) {
        *entry = Some((blob.downgrade(), index));
    }
    Some((blob, index))
}

/// The file backing is shared across faces. Each caller uses its own TTC index.
pub fn shared_system_font(path: &Path, usage: super::FontUsage) -> Option<ReaderFontBlob> {
    let (data, _) = shared_font_file(path, None, || {
        let bytes = Arc::new(std::fs::read(path).ok()?);
        Some((super::managed_font_blob(bytes, None, usage), 0))
    })?;
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FontUsage;

    #[test]
    fn a_replacement_does_not_change_live_windows_or_reuse_stale_bytes() {
        let path = std::env::temp_dir().join(format!(
            "torto-font-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, b"first").unwrap();
        let first = shared_system_font(&path, FontUsage::Ui).unwrap();
        let other = shared_system_font(&path, FontUsage::Ui).unwrap();
        assert_eq!(first.id(), other.id());
        std::fs::write(&path, b"second").unwrap();
        let second = shared_system_font(&path, FontUsage::Ui).unwrap();
        assert_ne!(second.id(), first.id());
        assert_eq!(first.as_ref(), b"first");
        assert_eq!(second.as_ref(), b"second");
        std::fs::remove_file(path).unwrap();
        assert!(other.downgrade().upgrade().is_some());
    }
}
