use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{ColorImage, Context, TextureHandle};
use sha2::{Digest, Sha256};

use super::background::BackgroundJob;

const BUDGET: usize = 32 * 1024 * 1024;
const READER_BUDGET: usize = 4 * 1024 * 1024;
type Key = (String, u32, [u32; 2]);
const SHELF_SIZE: [u32; 2] = [160, 228];

/// Keep file I/O and hashing off the UI thread. Books without a persisted
/// cover can still supply an embedded image from the active publication.
#[derive(Clone)]
pub(crate) enum CoverSource {
    File(PathBuf),
    Embedded(Arc<[u8]>),
}

impl From<&Path> for CoverSource {
    fn from(path: &Path) -> Self {
        Self::File(path.to_owned())
    }
}

impl From<&CoverSource> for CoverSource {
    fn from(source: &CoverSource) -> Self {
        source.clone()
    }
}

struct Entry {
    texture: TextureHandle,
    bytes: usize,
    touched: u64,
}

#[derive(Default)]
pub(crate) struct CoverCache {
    entries: HashMap<Key, Entry>,
    wanted: Vec<(Key, CoverSource)>,
    failed: HashSet<Key>,
    in_flight: HashSet<Key>,
    job: BackgroundJob<(u64, Vec<(Key, Option<ColorImage>)>)>,
    generation: u64,
    frame: u64,
}

impl CoverCache {
    #[cfg(test)]
    pub(crate) fn pending_decode_count(&self) -> usize {
        self.wanted.len()
    }
    pub fn begin_frame(&mut self, ctx: &Context) {
        self.frame = self.frame.wrapping_add(1);
        if let Some((generation, results)) = self.job.poll()
            && generation == self.generation
        {
            for (key, image) in results {
                self.in_flight.remove(&key);
                if let Some(image) = image {
                    let bytes = image.pixels.len() * 4;
                    let texture = ctx.load_texture(
                        format!(
                            "cover-thumbnail:{}:{}:{}x{}",
                            key.0, key.1, key.2[0], key.2[1]
                        ),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.entries.insert(
                        key,
                        Entry {
                            texture,
                            bytes,
                            // Only a lookup during layout pins a completed decode.
                            touched: self.frame.wrapping_sub(1),
                        },
                    );
                } else {
                    self.failed.insert(key);
                }
            }
        }
        self.wanted.clear();
    }

    pub fn texture(&mut self, ctx: &Context, id: &str, path: &Path) -> Option<TextureHandle> {
        self.texture_sized(ctx, id, path, SHELF_SIZE)
    }

    pub fn texture_sized(
        &mut self,
        ctx: &Context,
        id: &str,
        source: impl Into<CoverSource>,
        size: [u32; 2],
    ) -> Option<TextureHandle> {
        // Quantized DPI avoids generating a new texture for each small scale change.
        let scale = ctx.pixels_per_point().ceil().clamp(1.0, 4.0) as u32;
        let key = (id.to_owned(), scale, size);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.touched = self.frame;
            return Some(entry.texture.clone());
        }
        // A larger cached thumbnail can also serve a smaller view of this book.
        let cached = self
            .entries
            .keys()
            .filter(|(book, dpi, bounds)| {
                book == id && *dpi == scale && bounds[0] >= size[0] && bounds[1] >= size[1]
            })
            .min_by_key(|(_, _, bounds)| u64::from(bounds[0]) * u64::from(bounds[1]))
            .cloned();
        if let Some(entry) = cached.and_then(|key| self.entries.get_mut(&key)) {
            entry.touched = self.frame;
            return Some(entry.texture.clone());
        }
        if self.wanted.len() < 2
            && !self.failed.contains(&key)
            && !self.in_flight.contains(&key)
            && !self.wanted.iter().any(|(pending, _)| pending == &key)
        {
            self.wanted.push((key, source.into()));
        }
        None
    }

    pub fn spawn(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        wake: impl FnOnce() + Send + 'static,
    ) {
        if self.job.is_running() || self.wanted.is_empty() {
            return;
        }
        let requests = std::mem::take(&mut self.wanted);
        self.in_flight
            .extend(requests.iter().map(|(key, _)| key.clone()));
        let generation = self.generation;
        self.job.start(
            runtime,
            move || {
                let cache = crate::smoke::project_dirs()
                    .map(|dirs| dirs.cache_dir().join("cover-thumbnails-v2"));
                (
                    generation,
                    requests
                        .into_iter()
                        .map(|(key, source)| {
                            let image = thumbnail(&source, key.1, key.2, cache.as_deref()).ok();
                            (key, image)
                        })
                        .collect(),
                )
            },
            wake,
        );
    }

    pub fn trim(&mut self) {
        self.trim_to(BUDGET);
    }

    pub fn trim_for_reader(&mut self) {
        self.trim_to(READER_BUDGET);
    }

    fn trim_to(&mut self, budget: usize) {
        let mut bytes = self.bytes();
        let mut candidates = self
            .entries
            .iter()
            .filter(|(_, e)| e.touched != self.frame)
            .map(|(k, e)| (k.clone(), e.touched))
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(_, touched)| *touched);
        for (key, _) in candidates {
            if bytes <= budget {
                break;
            }
            if let Some(entry) = self.entries.remove(&key) {
                bytes -= entry.bytes;
            }
        }
    }

    /// Hidden windows may not paint again for a long time. Return only IDs
    /// whose last handle was dropped so the renderer can free them immediately.
    pub(crate) fn release_offscreen(&mut self, ctx: &Context) -> Vec<egui::TextureId> {
        self.cancel_pending();
        let mut removed = Vec::new();
        self.entries.retain(|_, entry| {
            if entry.touched == self.frame {
                return true;
            }
            removed.push(entry.texture.id());
            false
        });
        let manager = ctx.tex_manager();
        let manager = manager.read();
        removed.retain(|id| manager.meta(*id).is_none());
        removed
    }

    fn cancel_pending(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.wanted.clear();
        self.in_flight.clear();
    }

    pub fn suspend(&mut self) {
        self.cancel_pending();
        self.frame = self.frame.wrapping_add(1);
        self.trim_to(READER_BUDGET);
    }

    pub fn clear(&mut self) {
        self.cancel_pending();
        self.entries.clear();
        self.failed.clear();
    }

    pub fn remove(&mut self, id: &str) {
        // A completed worker must not resurrect a removed/replaced cover.
        self.generation = self.generation.wrapping_add(1);
        self.entries.retain(|(book, _, _), _| book != id);
        self.wanted.retain(|((book, _, _), _)| book != id);
        self.failed.retain(|(book, _, _)| book != id);
        self.in_flight.clear();
    }

    pub fn bytes(&self) -> usize {
        self.entries.values().map(|e| e.bytes).sum()
    }
}

// One small record per source, shared by all thumbnail dimensions. The PNGs
// remain content-addressed, so existing v2 thumbnails work on the first run.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CoverIndex {
    stamp: FileStamp,
    digest: [u8; 32],
}

fn index_path(cache: &Path, file: &Path) -> PathBuf {
    let key = Sha256::digest(file.as_os_str().as_encoded_bytes());
    cache.join("index-v1").join(format!("{key:x}.json"))
}

fn thumbnail_path(cache: &Path, digest: &[u8; 32], scale: u32, size: [u32; 2]) -> PathBuf {
    let digest = sha2::digest::Output::<Sha256>::from(*digest);
    cache.join(if size == SHELF_SIZE {
        format!("{digest:x}-{scale}.png")
    } else {
        format!("{digest:x}-{scale}-{}x{}.png", size[0], size[1])
    })
}

fn cached_image(path: &Path, bounds: [u32; 2]) -> Option<image::DynamicImage> {
    let bytes = fs::read(path).ok()?;
    image::load_from_memory(&bytes)
        .ok()
        .filter(|im| im.width() <= bounds[0] && im.height() <= bounds[1])
}

fn thumbnail(
    source: &CoverSource,
    scale: u32,
    size: [u32; 2],
    cache: Option<&Path>,
) -> Result<ColorImage, image::ImageError> {
    let bounds = size.map(|d| d * scale);
    let mut pending_index = None;
    let file_bytes;
    let bytes: &[u8] = match source {
        CoverSource::Embedded(bytes) => bytes,
        CoverSource::File(file) => {
            if let Some(cache) = cache
                && let Some(stamp) = FileStamp::read(file)
            {
                let index = index_path(cache, file);
                if let Ok(record) = fs::read(&index)
                    && let Ok(record) = serde_json::from_slice::<CoverIndex>(&record)
                    && record.stamp == stamp
                    && let Some(image) =
                        cached_image(&thumbnail_path(cache, &record.digest, scale, size), bounds)
                {
                    return Ok(color_image(image));
                }
                pending_index = Some((index, file, stamp));
            }
            file_bytes = fs::read(file)?;
            &file_bytes
        }
    };

    let digest = Sha256::digest(bytes).into();
    let path = cache.map(|dir| thumbnail_path(dir, &digest, scale, size));
    let image = if let Some(cached) = path.as_deref().and_then(|p| cached_image(p, bounds)) {
        cached
    } else {
        let image = rebook_layout::image_processing::resize(
            image::load_from_memory(bytes)?,
            bounds,
            image::imageops::FilterType::Lanczos3,
        );
        if let Some(path) = path {
            let mut encoded = Cursor::new(Vec::new());
            if image
                .write_to(&mut encoded, image::ImageFormat::Png)
                .is_ok()
            {
                let _ = crate::persistence::write_bytes_atomic(&path, encoded.get_ref());
            }
        }
        image
    };
    // Never associate an old digest with a file replaced during this job.
    if let Some((index, file, stamp)) = pending_index
        && FileStamp::read(file).as_ref() == Some(&stamp)
    {
        let _ = crate::persistence::write_json_atomic(&index, &CoverIndex { stamp, digest });
    }
    Ok(color_image(image))
}

fn color_image(image: image::DynamicImage) -> ColorImage {
    let rgba = image.into_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_thumbnail_skips_original_and_invalidates_after_replacement() {
        let dir = std::env::temp_dir().join(format!("torto-cover-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("book.cover");
        let source = CoverSource::File(file.clone());
        let cache = dir.join("cache");
        let index = index_path(&cache, &file);
        let load = || thumbnail(&source, 1, SHELF_SIZE, Some(&cache)).unwrap();

        // An intentionally undecodable source proves that a warm index hit
        // does not need to hash or decode the original.
        fs::write(&file, b"not an image").unwrap();
        let digest = [7; 32];
        let record = CoverIndex {
            stamp: FileStamp::read(&file).unwrap(),
            digest,
        };
        crate::persistence::write_json_atomic(&index, &record).unwrap();
        let png = thumbnail_path(&cache, &digest, 1, SHELF_SIZE);
        image::DynamicImage::new_rgb8(2, 3).save(&png).unwrap();
        assert_eq!(load().size, [2, 3]);

        let original = image::DynamicImage::new_rgb8(320, 456);
        original
            .save_with_format(&file, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(load().size, [160, 228]);
        let digest = Sha256::digest(fs::read(&file).unwrap());
        let thumbnail_file = cache.join(format!("{digest:x}-1.png"));
        assert!(thumbnail_file.is_file());
        fs::write(&index, b"corrupt index").unwrap();
        assert_eq!(load().size, [160, 228]);
        let restored: CoverIndex = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
        assert_eq!(&restored.digest[..], &digest[..]);
        fs::write(&thumbnail_file, b"corrupt thumbnail").unwrap();
        assert_eq!(load().size, [160, 228]);
        assert!(cached_image(&thumbnail_file, SHELF_SIZE).is_some());
        assert_eq!(
            thumbnail(&source, 2, SHELF_SIZE, Some(&cache))
                .unwrap()
                .size,
            [320, 456]
        );
        assert_eq!(
            thumbnail(&source, 1, [48, 72], Some(&cache)).unwrap().size[0],
            48
        );
        fs::remove_file(&file).unwrap();
        assert!(thumbnail(&source, 1, SHELF_SIZE, Some(&cache)).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_one_batch_of_paths_is_queued_per_frame() {
        let mut cache = CoverCache::default();
        let ctx = Context::default();
        for _ in 0..3 {
            cache.begin_frame(&ctx);
            for i in 0..40 {
                cache.texture(&ctx, &i.to_string(), Path::new("not-read-on-ui-thread"));
            }
            assert_eq!(cache.pending_decode_count(), 2);
            assert!(cache.failed.is_empty());
        }
    }

    #[test]
    fn suspended_cover_worker_cannot_restore_stale_textures() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        let generation = cache.generation;
        let (sender, receiver) = std::sync::mpsc::channel();
        cache.job.start(
            &runtime,
            move || {
                (
                    generation,
                    vec![(
                        ("old-book".into(), 1, SHELF_SIZE),
                        Some(ColorImage::new([1, 1], vec![egui::Color32::WHITE])),
                    )],
                )
            },
            move || {
                sender.send(()).unwrap();
            },
        );
        cache.suspend();
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        cache.begin_frame(&ctx);
        assert!(cache.entries.is_empty());
        assert!(!cache.job.is_running());
    }

    #[test]
    fn cover_budget_evicts_oldest_and_pins_visible_cards() {
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        for (id, tick) in [("old", 0), ("recent", 1), ("visible", 2)] {
            let texture = ctx.load_texture(
                id,
                ColorImage::new([1, 1], vec![egui::Color32::WHITE]),
                egui::TextureOptions::LINEAR,
            );
            cache.entries.insert(
                (id.into(), 1, SHELF_SIZE),
                Entry {
                    texture,
                    bytes: 4,
                    touched: tick,
                },
            );
        }
        cache.frame = 2;
        cache.trim_to(8);
        assert!(!cache.entries.contains_key(&("old".into(), 1, SHELF_SIZE)));
        assert!(
            cache
                .entries
                .contains_key(&("visible".into(), 1, SHELF_SIZE))
        );
        assert_eq!(cache.bytes(), 8);
    }
    #[test]
    fn pressure_releases_only_unshared_offscreen_textures_and_cancels_pending_work() {
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        cache.begin_frame(&ctx);
        let mut shared = None;
        let mut released = None;
        for name in ["offscreen", "visible", "shared"] {
            let texture = ctx.load_texture(
                name,
                ColorImage::new([1, 1], vec![egui::Color32::WHITE]),
                egui::TextureOptions::LINEAR,
            );
            match name {
                "shared" => shared = Some(texture.clone()),
                "offscreen" => released = Some(texture.id()),
                _ => {}
            }
            cache.entries.insert(
                (name.into(), 1, SHELF_SIZE),
                Entry {
                    texture,
                    bytes: 4,
                    touched: if name == "visible" { cache.frame } else { 0 },
                },
            );
        }
        let generation = cache.generation;
        cache.in_flight.insert(("pending".into(), 1, SHELF_SIZE));
        cache.texture(&ctx, "next", Path::new("next.png"));
        assert_eq!(cache.release_offscreen(&ctx), vec![released.unwrap()]);
        assert_ne!(cache.generation, generation);
        assert!(cache.in_flight.is_empty() && cache.wanted.is_empty());
        assert_eq!(cache.bytes(), 4);
        assert!(cache.release_offscreen(&ctx).is_empty());
        let shared = shared.unwrap();
        assert!(ctx.tex_manager().read().meta(shared.id()).is_some());
        cache.begin_frame(&ctx);
        assert!(
            cache
                .texture(&ctx, "visible", Path::new("visible.png"))
                .is_some()
        );
        assert_eq!(cache.pending_decode_count(), 0);
    }

    #[test]
    fn large_cover_is_reduced_to_the_physical_card_size() {
        let image = image::DynamicImage::new_rgba8(2007, 2719);
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let source = CoverSource::Embedded(png.into_inner().into());
        let result = thumbnail(&source, 2, SHELF_SIZE, None).unwrap();
        assert!(result.size[0] <= 320 && result.size[1] <= 456);
        assert!(result.pixels.len() * 4 < 600_000);
        for size in [[48, 72], [100, 150], [52, 74]] {
            let result = thumbnail(&source, 2, size, None).unwrap();
            assert!(result.size[0] <= size[0] as usize * 2);
            assert!(result.size[1] <= size[1] as usize * 2);
        }
    }

    #[test]
    fn statistics_and_reader_reuse_a_larger_shelf_texture_without_copying_cover_bytes() {
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        let texture = ctx.load_texture(
            "shared-cover",
            ColorImage::new([160, 228], vec![egui::Color32::WHITE; 160 * 228]),
            egui::TextureOptions::LINEAR,
        );
        let expected = texture.id();
        cache.entries.insert(
            ("book".into(), 1, SHELF_SIZE),
            Entry {
                texture,
                bytes: 160 * 228 * 4,
                touched: 0,
            },
        );
        cache.begin_frame(&ctx);
        for size in [[48, 72], [100, 150], [52, 74]] {
            assert_eq!(
                cache
                    .texture_sized(&ctx, "book", Path::new("unused.cover"), size)
                    .unwrap()
                    .id(),
                expected
            );
        }
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.wanted.is_empty());
        assert_eq!(cache.entries.values().next().unwrap().touched, cache.frame);
    }

    #[test]
    fn reader_cover_is_prepared_by_worker_and_removed_results_cannot_return() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        let image = image::DynamicImage::new_rgb8(400, 600);
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let source = CoverSource::Embedded(png.into_inner().into());
        let (sender, receiver) = std::sync::mpsc::channel();
        cache.begin_frame(&ctx);
        assert!(
            cache
                .texture_sized(&ctx, "reader", &source, [52, 74])
                .is_none()
        );
        assert_eq!(cache.wanted.len(), 1);
        assert!(cache.entries.is_empty());
        cache.spawn(&runtime, move || {
            sender.send(()).unwrap();
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        cache.begin_frame(&ctx);
        let texture = cache
            .texture_sized(&ctx, "reader", &source, [52, 74])
            .unwrap();
        assert!(texture.size()[0] <= 52 && texture.size()[1] <= 74);
        assert!(cache.wanted.is_empty());
        cache.remove("reader");
        let (sender, receiver) = std::sync::mpsc::channel();
        cache.texture_sized(&ctx, "reader", &source, [52, 74]);
        cache.spawn(&runtime, move || {
            sender.send(()).unwrap();
        });
        cache.remove("reader");
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        cache.begin_frame(&ctx);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn repeated_statistics_frames_do_not_duplicate_pending_decodes() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = Context::default();
        let mut cache = CoverCache::default();
        let image = image::DynamicImage::new_rgba8(100, 150);
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let source = CoverSource::Embedded(png.into_inner().into());
        let (sender, receiver) = std::sync::mpsc::channel();
        assert!(
            cache
                .texture_sized(&ctx, "book", &source, [48, 72])
                .is_none()
        );
        cache.spawn(&runtime, move || {
            sender.send(()).unwrap();
        });
        for _ in 0..5 {
            cache.begin_frame(&ctx);
            cache.texture_sized(&ctx, "book", &source, [48, 72]);
            assert!(cache.wanted.is_empty());
        }
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        cache.begin_frame(&ctx);
        assert!(
            cache
                .texture_sized(&ctx, "book", &source, [48, 72])
                .is_some()
        );
        assert!(cache.in_flight.is_empty());
    }
}
