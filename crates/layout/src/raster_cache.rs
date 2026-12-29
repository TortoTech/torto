use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex};

use super::*;

const BUDGET: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterOrigin {
    pub href: PublicationUrl,
    pub width: u32,
    pub height: u32,
}

#[derive(Default, Clone, Copy)]
pub struct RasterCacheStats {
    pub bytes: usize,
    pub images: usize,
    pub hits: u64,
    pub misses: u64,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, (RasterImage, u64)>,
    variants: HashMap<u64, u64>,
    owners: HashMap<u64, (String, bool)>,
    mode_generations: HashMap<(String, bool), u64>,
    protected: HashMap<(String, bool), HashSet<u64>>,
    clock: u64,
    generation: u64,
    stats: RasterCacheStats,
}
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

pub fn raster_cache_stats() -> RasterCacheStats {
    CACHE.lock().map(|c| c.stats).unwrap_or_default()
}

pub(super) fn generation() -> u64 {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).generation
}

pub fn clear_raster_cache() {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let generation = cache.generation.wrapping_add(1);
    *cache = Cache {
        generation,
        ..Cache::default()
    };
}

/// Removes pixels belonging to one inactive publication view. Runs on a
/// retirement worker; in-flight decodes cannot insert into the retired view.
pub fn retire_publication_rasters(publication_id: &str, fixed_page: bool) {
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    cache.retire_view(publication_id, fixed_page);
}

pub(super) fn raster(
    width: u32,
    height: u32,
    pixels: Arc<[u8]>,
    origin: Option<RasterOrigin>,
) -> RasterImage {
    RasterImage {
        deferred: None,
        origin,
        blob: Some(peniko::Blob::new(Arc::new(pixels.clone()))),
        width,
        height,
        pixels,
    }
}

/// Pixel-free resource descriptor. Layout and retained commands never own the
/// decoded allocation; only the bounded cache and active scenes do.
#[derive(Clone, Debug)]
pub struct DeferredRaster {
    key: u64,
    resource_key: u64,
    owner: (String, bool),
    generation: u64,
    block: ImageBlock,
    generated: Option<Arc<dyn RasterTask>>,
    source_owned: bool,
    immutable_encoded: bool,
    target: [u32; 2],
    dimensions: [u32; 2],
}

pub(super) trait RasterTask: std::fmt::Debug + Send + Sync {
    fn render(&self) -> Result<RasterImage, LayoutError>;
}

impl DeferredRaster {
    pub(super) fn with_generated(
        &self,
        identity: u64,
        dimensions: [u32; 2],
        task: Arc<dyn RasterTask>,
    ) -> RasterImage {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        "generated-composite-v1".hash(&mut hash);
        self.owner.hash(&mut hash);
        identity.hash(&mut hash);
        dimensions.hash(&mut hash);
        let key = hash.finish();
        let mut request = self.clone();
        request.key = key;
        request.resource_key = key;
        request.dimensions = dimensions;
        request.target = dimensions;
        request.generated = Some(task);
        RasterImage {
            deferred: Some(request),
            origin: None,
            blob: None,
            width: dimensions[0],
            height: dimensions[1],
            pixels: Arc::from([]),
        }
    }

    pub(super) fn render_generated(&self) -> Result<RasterImage, LayoutError> {
        if let Some(image) = self.ready() {
            return Ok(image);
        }
        self.generated
            .as_ref()
            .ok_or_else(|| {
                PublicationError::InvalidPublication(
                    "Composite requires prepared formula pixels".into(),
                )
            })?
            .render()
    }
    /// Keep visible resources resident without retaining pixels in chapter IR.
    /// Returns false on contention; the caller must never wait on the UI.
    pub fn protect_visible(source: &dyn BookSource, requests: impl Iterator<Item = Self>) -> bool {
        let owner = (
            source.book().id.to_string(),
            source.book().metadata.layout == RenditionLayout::PrePaginated,
        );
        let requests = requests.filter(|r| r.owner == owner).collect::<Vec<_>>();
        let Ok(mut cache) = CACHE.try_lock() else {
            return false;
        };
        let keys = requests
            .iter()
            .map(|r| {
                if cache.entries.contains_key(&r.key) {
                    return r.key;
                }
                cache
                    .variants
                    .iter()
                    .filter_map(|(key, resource)| {
                        let (image, _) = cache.entries.get(key)?;
                        (*resource == r.resource_key && sufficient_detail(image, r.target))
                            .then_some((*key, image.pixels.len()))
                    })
                    .min_by_key(|(_, bytes)| *bytes)
                    .map_or(r.key, |(key, _)| key)
            })
            .collect();
        // Pin only the selected resolution, releasing obsolete DPI buckets.
        // The desktop has one active reading viewport. Replacing pins also
        // releases the previous book when a file is opened directly over it.
        cache.protected.clear();
        cache.protected.insert(owner, keys);
        true
    }

    /// Build an interest for a zoomed XHTML image without touching the archive.
    /// Generated images and source-owned (PDF/SVG) pixels have their own policy.
    pub fn zoomed(&self, source: &dyn BookSource, scale: f32) -> Self {
        if !self.immutable_encoded || scale <= 1.0 || !scale.is_finite() {
            return self.clone();
        }
        let mut request = self.clone();
        let bucket = (scale * 2.).ceil() / 2.;
        let mut target = self
            .target
            .map(|n| (n as f32 * bucket).ceil().min(8192.) as u32);
        let cost = f64::from(target[0]) * f64::from(target[1]);
        if cost > 8_000_000. {
            let shrink = (8_000_000. / cost).sqrt();
            target = target.map(|n| (f64::from(n) * shrink).max(1.) as u32);
        }
        if target[0] > self.target[0] && target[1] > self.target[1] {
            request.target = target;
            (request.resource_key, request.key) =
                immutable_encoded_keys(source, &self.block, self.dimensions, target);
        }
        request
    }

    /// Keep the existing frame usable during a zoom while the higher-resolution
    /// variant is decoded in the normal, budgeted image queue.
    pub fn best_ready(&self) -> Option<RasterImage> {
        if !self.immutable_encoded {
            return self.ready();
        }
        let mut cache = CACHE.try_lock().ok()?;
        if !self.valid(&cache) {
            return None;
        }
        let key = cache
            .variants
            .iter()
            .filter(|(_, resource)| **resource == self.resource_key)
            .filter_map(|(key, _)| Some((*key, cache.entries.get(key)?.0.pixels.len())))
            .max_by_key(|(_, bytes)| *bytes)?
            .0;
        cache.hit(key)
    }

    pub fn can_prefetch(&self) -> bool {
        let Ok(cache) = CACHE.try_lock() else {
            return false;
        };
        let protected_bytes: usize = cache
            .entries
            .iter()
            .filter(|(key, _)| cache.is_protected(**key))
            .map(|(_, (raster, _))| raster.pixels.len())
            .sum();
        protected_bytes.saturating_add(self.estimated_bytes()) <= BUDGET
    }

    pub fn key(&self) -> u64 {
        self.key ^ self.generation.rotate_left(17)
    }

    pub fn estimated_bytes(&self) -> usize {
        if self.source_owned {
            return (self.dimensions[0] as usize)
                .saturating_mul(self.dimensions[1] as usize)
                .saturating_mul(4);
        }
        let scale = (f64::from(self.target[0]) / f64::from(self.dimensions[0]))
            .min(f64::from(self.target[1]) / f64::from(self.dimensions[1]))
            .min(1.0);
        let width = (f64::from(self.dimensions[0]) * scale).round().max(1.0) as usize;
        let height = (f64::from(self.dimensions[1]) * scale).round().max(1.0) as usize;
        width.saturating_mul(height).saturating_mul(4)
    }

    /// UI-safe cache lookup: never waits for source I/O, a codec, or a lock.
    pub fn ready(&self) -> Option<RasterImage> {
        let mut cache = CACHE.try_lock().ok()?;
        self.ready_in_cache(&mut cache)
    }

    // Tests inspect residency after synchronous loading/retirement. A busy UI
    // lookup means "try again", not "missing pixels", so await the lock here.
    #[cfg(test)]
    pub(super) fn ready_for_test(&self) -> Option<RasterImage> {
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        self.ready_in_cache(&mut cache)
    }

    fn ready_in_cache(&self, cache: &mut Cache) -> Option<RasterImage> {
        if !self.valid(cache) {
            return None;
        }
        let key = cache
            .entries
            .contains_key(&self.key)
            .then_some(self.key)
            .or_else(|| {
                cache
                    .variants
                    .iter()
                    .filter_map(|(key, resource)| {
                        let (image, _) = cache.entries.get(key)?;
                        (*resource == self.resource_key && sufficient_detail(image, self.target))
                            .then_some((*key, image.pixels.len()))
                    })
                    .min_by_key(|(_, bytes)| *bytes)
                    .map(|(key, _)| key)
            })?;
        cache.hit(key)
    }

    fn valid(&self, cache: &Cache) -> bool {
        cache.generation == self.generation
    }

    /// Background-only materialization. A retired descriptor cannot repopulate
    /// the cache, including when retirement happens during decoding.
    pub fn load(&self, source: &dyn BookSource) -> Result<(), LayoutError> {
        self.load_guarded(source, || true)
    }

    pub fn load_guarded(
        &self,
        source: &dyn BookSource,
        needed: impl Fn() -> bool,
    ) -> Result<(), LayoutError> {
        self.resolve(source, needed, BUDGET, None).map(|_| ())
    }

    /// Blocking, single-pass bitmap renderers need the actual pixels even
    /// when this image exceeds their cache budget or is immediately evicted.
    pub fn load_for_paint(
        &self,
        source: &dyn BookSource,
        budget: usize,
    ) -> Result<Option<RasterImage>, LayoutError> {
        self.resolve(source, || true, budget, None)
    }

    /// Resolve for a half-resolution scroll canvas. Generated and source-owned
    /// rasters have their own sizing rules. Keep small originals shared as well.
    pub fn load_preview_for_paint(
        &self,
        source: &dyn BookSource,
        budget: usize,
    ) -> Result<Option<RasterImage>, LayoutError> {
        let target = self.target.map(|size| size.div_ceil(2).max(1));
        if self.source_owned || self.generated.is_some()
            || (self.dimensions[0] <= target[0] && self.dimensions[1] <= target[1])
        {
            return self.load_for_paint(source, budget);
        }
        self.resolve(source, || true, budget, Some(target))
    }

    fn resolve(
        &self,
        source: &dyn BookSource,
        needed: impl Fn() -> bool,
        budget: usize,
        preview: Option<[u32; 2]>,
    ) -> Result<Option<RasterImage>, LayoutError> {
        if !needed() {
            return Ok(None);
        }
        // Keep the original descriptor intact for source validation. Preview
        // pixels must never satisfy a normal paint, even at a lower zoom.
        let cache_key = if preview.is_some() {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            "scroll-preview-v1".hash(&mut hash);
            self.key.hash(&mut hash);
            hash.finish()
        } else {
            self.key
        };
        // Capture the view epoch at dispatch, not at metadata preparation. A
        // rapid PDF mode round-trip can retire a view after its next layout has
        // already been prepared; that active layout must remain loadable.
        let mode_generation = {
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(image) = self.ready_in_cache(&mut cache) {
                return Ok(Some(image));
            }
            if !self.valid(&cache) {
                return Err(PublicationError::InvalidPublication(
                    "Image cache lease expired".into(),
                )
                .into());
            }
            if preview.is_some() && let Some(image) = cache.hit(cache_key) {
                return Ok(Some(image));
            }
            cache
                .mode_generations
                .get(&self.owner)
                .copied()
                .unwrap_or_default()
        };
        let image = if let Some(task) = &self.generated {
            task.render()?
        } else if self.source_owned {
            let dimensions = source.raster_resource_dimensions(&self.block.href)?;
            let (resource_key, key) = owned_keys(source, &self.block, self.dimensions, self.target);
            if dimensions != Some(self.dimensions)
                || key != self.key
                || resource_key != self.resource_key
            {
                return Err(PublicationError::InvalidPublication(
                    "Source raster changed during preparation".into(),
                )
                .into());
            }
            if !needed() {
                return Ok(None);
            }
            let image = source
                .raster_resource(&self.block.href)?
                .ok_or_else(|| PublicationError::ResourceNotFound(self.block.href.to_string()))?;
            if [image.width, image.height] != self.dimensions {
                return Err(PublicationError::InvalidPublication(
                    "Source raster dimensions changed during rendering".into(),
                )
                .into());
            }
            raster(image.width, image.height, image.pixels, None)
        } else {
            let resource = {
                let _timing = timing::stage(timing::TimingStage::ImageSource);
                source.resource(&self.block.href)?
            };
            // Revalidate sources with no resource revision, before publishing pixels.
            let (resource_key, key) = if self.immutable_encoded {
                if source.image_resource_dimensions(&self.block.href)? != Some(self.dimensions) {
                    return Err(PublicationError::InvalidPublication(
                        "Encoded image dimensions changed during preparation".into(),
                    )
                    .into());
                }
                immutable_encoded_keys(source, &self.block, self.dimensions, self.target)
            } else {
                encoded_keys(source, &self.block, &resource.bytes, self.target)
            };
            if !needed() {
                return Ok(None);
            }
            if key != self.key || resource_key != self.resource_key {
                return Err(PublicationError::InvalidPublication(
                    "Image resource changed during preparation".into(),
                )
                .into());
            }
            let decoded = {
                let _timing = timing::stage(timing::TimingStage::ImageDecode);
                image::load_from_memory(&resource.bytes)?
            };
            if self.immutable_encoded && [decoded.width(), decoded.height()] != self.dimensions {
                return Err(PublicationError::InvalidPublication(
                    "Encoded image metadata does not match its pixels".into(),
                )
                .into());
            }
            if !needed() {
                return Ok(None);
            }
            match preview {
                Some(target) => display_raster_filtered(
                    decoded, &self.block.href, target, image::imageops::FilterType::Triangle,
                ),
                None => display_raster(decoded, &self.block.href, self.target),
            }
        };
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if !needed() {
            return Ok(None);
        }
        if !self.valid(&cache) {
            return Err(
                PublicationError::InvalidPublication("Image cache lease expired".into()).into(),
            );
        }
        if cache
            .mode_generations
            .get(&self.owner)
            .copied()
            .unwrap_or_default()
            != mode_generation
        {
            // Reject this in-flight result; a still-visible image can retry
            // under the new epoch without caching a permanent decode failure.
            return Ok(None);
        }
        cache.clock = cache.clock.wrapping_add(1);
        cache.stats.misses += 1;
        cache.owners.insert(cache_key, self.owner.clone());
        if preview.is_none() {
            cache.variants.insert(cache_key, self.resource_key);
        }
        let result = cache.insert(cache_key, image, budget.min(BUDGET));
        if !cache.entries.contains_key(&cache_key) {
            cache.owners.remove(&cache_key);
            cache.variants.remove(&cache_key);
        }
        Ok(Some(result))
    }
}

fn encoded_keys(
    source: &dyn BookSource,
    block: &ImageBlock,
    bytes: &[u8],
    target: [u32; 2],
) -> (u64, u64) {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    source.book().id.hash(&mut hash);
    (source.book().metadata.layout == RenditionLayout::PrePaginated).hash(&mut hash);
    block.href.hash(&mut hash);
    false.hash(&mut hash);
    bytes.hash(&mut hash);
    let resource_key = hash.finish();
    target.hash(&mut hash);
    (resource_key, hash.finish())
}

fn owned_keys(
    source: &dyn BookSource,
    block: &ImageBlock,
    dimensions: [u32; 2],
    target: [u32; 2],
) -> (u64, u64) {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    "source-owned-raster-v1".hash(&mut hash);
    source.book().id.hash(&mut hash);
    source.content_revision().hash(&mut hash);
    block.href.hash(&mut hash);
    dimensions.hash(&mut hash);
    let resource_key = hash.finish();
    target.hash(&mut hash);
    (resource_key, hash.finish())
}

fn immutable_encoded_keys(
    source: &dyn BookSource,
    block: &ImageBlock,
    dimensions: [u32; 2],
    target: [u32; 2],
) -> (u64, u64) {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    "immutable-encoded-image-v1".hash(&mut hash);
    source.book().id.hash(&mut hash);
    source.content_revision().hash(&mut hash);
    block.href.hash(&mut hash);
    dimensions.hash(&mut hash);
    let resource_key = hash.finish();
    target.hash(&mut hash);
    (resource_key, hash.finish())
}

pub(super) fn prepare(
    source: &dyn BookSource,
    block: &ImageBlock,
    target: [u32; 2],
    generation: u64,
) -> Result<RasterImage, LayoutError> {
    let _timing = timing::stage(timing::TimingStage::ImageMetadata);
    // Preserve formula details for original-format display and image fallback.
    let target = if block.formula_image || block.formula.is_some() {
        [u32::MAX; 2]
    } else {
        target
    };
    let source_dimensions = source.raster_resource_dimensions(&block.href)?;
    let encoded_dimensions = if source_dimensions.is_none() {
        source
            .image_resource_dimensions(&block.href)?
            .filter(|[w, h]| *w > 0 && *h > 0)
    } else {
        None
    };
    let (width, height, resource_key, key) = if let Some([width, height]) = source_dimensions {
        let (resource_key, key) = owned_keys(source, block, [width, height], target);
        (width, height, resource_key, key)
    } else if let Some([width, height]) = encoded_dimensions {
        let (resource_key, key) = immutable_encoded_keys(source, block, [width, height], target);
        (width, height, resource_key, key)
    } else {
        let resource = source.resource(&block.href)?;
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(&resource.bytes))
            .with_guessed_format()
            .map_err(image::ImageError::IoError)?
            .into_dimensions()?;
        let (resource_key, key) = encoded_keys(source, block, &resource.bytes, target);
        (width, height, resource_key, key)
    };
    let owner = (
        source.book().id.to_string(),
        source.book().metadata.layout == RenditionLayout::PrePaginated,
    );
    Ok(RasterImage {
        origin: Some(RasterOrigin {
            href: block.href.clone(),
            width,
            height,
        }),
        deferred: Some(DeferredRaster {
            key,
            resource_key,
            owner,
            generation,
            block: block.clone(),
            generated: None,
            source_owned: source_dimensions.is_some(),
            immutable_encoded: encoded_dimensions.is_some(),
            target,
            dimensions: [width.max(1), height.max(1)],
        }),
        blob: None,
        width,
        height,
        pixels: Arc::from([]),
    })
}

pub(super) fn prepare_generated(
    source: &dyn BookSource,
    identity: u64,
    dimensions: [u32; 2],
    task: Arc<dyn RasterTask>,
    generation: u64,
) -> RasterImage {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    "generated-raster-v1".hash(&mut hash);
    source.book().id.hash(&mut hash);
    (source.book().metadata.layout == RenditionLayout::PrePaginated).hash(&mut hash);
    identity.hash(&mut hash);
    dimensions.hash(&mut hash);
    let key = hash.finish();
    RasterImage {
        width: dimensions[0],
        height: dimensions[1],
        pixels: Arc::from([]),
        blob: None,
        origin: None,
        deferred: Some(DeferredRaster {
            key,
            resource_key: key,
            owner: (
                source.book().id.to_string(),
                source.book().metadata.layout == RenditionLayout::PrePaginated,
            ),
            generation,
            block: ImageBlock {
                decoration: None,
                href: PublicationUrl::parse(&format!("Generated/{key:016x}.svg"))
                    .expect("generated resource URL"),
                alt: String::new(),
                style: Default::default(),
                source: None,
                text_layer: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
            },
            generated: Some(task),
            source_owned: false,
            immutable_encoded: false,
            target: dimensions,
            dimensions,
        }),
    }
}

pub fn load_original_raster(
    source: &dyn BookSource,
    href: &PublicationUrl,
) -> Result<RasterImage, LayoutError> {
    if let Some(image) = source.raster_resource(href)? {
        return Ok(raster(image.width, image.height, image.pixels, None));
    }
    let resource = source.resource(href)?;
    let decoded = image::load_from_memory(&resource.bytes)?.into_rgba8();
    Ok(raster(
        decoded.width(),
        decoded.height(),
        decoded.into_raw().into(),
        None,
    ))
}

fn display_raster(
    image: image::DynamicImage,
    href: &PublicationUrl,
    target: [u32; 2],
) -> RasterImage {
    display_raster_filtered(image, href, target, image::imageops::FilterType::Lanczos3)
}

fn display_raster_filtered(
    image: image::DynamicImage,
    href: &PublicationUrl,
    target: [u32; 2],
    filter: image::imageops::FilterType,
) -> RasterImage {
    let _timing = timing::stage(timing::TimingStage::ImagePixels);
    let (width, height) = (image.width(), image.height());
    let reduced = width > target[0] || height > target[1];
    let decoded = if reduced {
        image_processing::resize(image, target, filter)
    } else {
        image
    }
    .into_rgba8();
    raster(
        decoded.width(),
        decoded.height(),
        decoded.into_raw().into(),
        reduced.then(|| RasterOrigin {
            href: href.clone(),
            width,
            height,
        }),
    )
}

impl Cache {
    fn hit(&mut self, key: u64) -> Option<RasterImage> {
        let (image, touched) = self.entries.get_mut(&key)?;
        self.clock = self.clock.wrapping_add(1);
        *touched = self.clock;
        Some(image.clone())
    }

    fn is_protected(&self, key: u64) -> bool {
        self.owners
            .get(&key)
            .and_then(|owner| self.protected.get(owner))
            .is_some_and(|keys| keys.contains(&key))
    }

    fn retire_view(&mut self, publication_id: &str, fixed_page: bool) {
        let owner = (publication_id.to_owned(), fixed_page);
        self.protected.remove(&owner);
        let epoch = self.mode_generations.entry(owner.clone()).or_default();
        *epoch = epoch.wrapping_add(1);
        let retired = self
            .owners
            .iter()
            .filter(|(_, value)| **value == owner)
            .map(|(key, _)| *key)
            .collect::<Vec<_>>();
        for key in retired {
            self.owners.remove(&key);
            self.variants.remove(&key);
            if let Some((image, _)) = self.entries.remove(&key) {
                self.stats.bytes -= image.pixels.len();
            }
        }
        self.stats.images = self.entries.len();
    }

    fn insert(&mut self, key: u64, mut raster: RasterImage, budget: usize) -> RasterImage {
        // Foreground layout and prefetch share the same Blob ID even if both
        // finished decoding at once.
        if let Some((existing, _)) = self.entries.get(&key) {
            return existing.clone();
        }
        // Generated formulas and composites provide pixels without a Blob.
        // Publish one shared paint identity with the cache entry, just as for
        // decoded images; a ready raster must also be drawable by the renderer.
        if raster.blob.is_none() {
            raster.blob = Some(peniko::Blob::new(Arc::new(raster.pixels.clone())));
        }
        if raster.pixels.len() <= budget {
            while self.stats.bytes + raster.pixels.len() > budget {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .filter(|(key, _)| !self.is_protected(**key))
                    .min_by_key(|(_, (_, tick))| *tick)
                    .map(|(key, _)| *key)
                else {
                    if self.is_protected(key) {
                        break;
                    }
                    // Speculation cannot push out visible pixels or expand
                    // the soft budget reserved for the active viewport.
                    return raster;
                };
                if let Some((image, _)) = self.entries.remove(&oldest) {
                    self.owners.remove(&oldest);
                    self.variants.remove(&oldest);
                    self.stats.bytes -= image.pixels.len();
                }
            }
            self.stats.bytes += raster.pixels.len();
            self.entries.insert(key, (raster.clone(), self.clock));
            self.stats.images = self.entries.len();
        }
        raster
    }
}

pub(super) fn load(
    source: &dyn BookSource,
    block: &ImageBlock,
    target: [u32; 2],
    generation: u64,
) -> Result<RasterImage, LayoutError> {
    let _timing = timing::stage(timing::TimingStage::ImageCache);
    let owner = (
        source.book().id.to_string(),
        source.book().metadata.layout == RenditionLayout::PrePaginated,
    );
    let mode_generation = {
        let cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        cache
            .mode_generations
            .get(&owner)
            .copied()
            .unwrap_or_default()
    };
    // PDF text coordinates and formulas require exact pixels; they still reuse
    // decoded data and its upload identity.
    let exact = block.text_layer.is_some() || block.formula_image || block.formula.is_some();
    let owned_dimensions = source.raster_resource_dimensions(&block.href)?;
    if owned_dimensions.is_some() {
        let prepared = prepare(source, block, target, generation)?;
        if let Some(request) = prepared.deferred.as_ref() {
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(image) = request.ready_in_cache(&mut cache) {
                cache.stats.hits += 1;
                return Ok(image);
            }
        }
    }
    let (decoded, encoded) = {
        let _timing = timing::stage(timing::TimingStage::ImageSource);
        let decoded = source.raster_resource(&block.href)?;
        let encoded = if decoded.is_none() {
            Some(source.resource(&block.href)?)
        } else {
            None
        };
        (decoded, encoded)
    };
    let immutable_dimensions = if decoded.is_none() {
        source
            .image_resource_dimensions(&block.href)?
            .filter(|[w, h]| *w > 0 && *h > 0)
    } else {
        None
    };
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    source.book().id.hash(&mut hash);
    owner.1.hash(&mut hash);
    block.href.hash(&mut hash);
    exact.hash(&mut hash);
    if let Some(image) = &decoded {
        image.width.hash(&mut hash);
        image.height.hash(&mut hash);
        image.pixels.hash(&mut hash);
    } else if let Some(resource) = &encoded {
        resource.bytes.hash(&mut hash);
    }
    let resource_key = hash.finish();
    if !exact {
        target.hash(&mut hash);
    }
    let key = hash.finish();
    let (resource_key, key) = if let Some(dimensions) = owned_dimensions {
        if decoded.as_ref().is_none_or(|image| [image.width, image.height] != dimensions) {
            return Err(PublicationError::InvalidPublication("Source raster dimensions changed during rendering".into()).into());
        }
        owned_keys(source, block, dimensions, if exact { [u32::MAX; 2] } else { target })
    } else if let Some(dimensions) = immutable_dimensions {
        immutable_encoded_keys(
            source,
            block,
            dimensions,
            if exact { [u32::MAX; 2] } else { target },
        )
    } else {
        (resource_key, key)
    };
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.clock = cache.clock.wrapping_add(1);
        let clock = cache.clock;
        // Reuse the smallest sufficiently detailed variant, preserving its Blob
        // identity. A viewport/DPI bucket change must not decode the resource
        // again when retained pixels already meet the requested resolution.
        let reusable = (!exact)
            .then(|| {
                cache
                    .variants
                    .iter()
                    .filter_map(|(candidate, resource)| {
                        let (image, _) = cache.entries.get(candidate)?;
                        (*resource == resource_key && sufficient_detail(image, target))
                            .then_some((*candidate, image.pixels.len()))
                    })
                    .min_by_key(|(_, bytes)| *bytes)
                    .map(|(candidate, _)| candidate)
            })
            .flatten();
        let hit = cache.entries.contains_key(&key).then_some(key).or(reusable);
        if let Some((image, touched)) = hit.and_then(|key| cache.entries.get_mut(&key)) {
            *touched = clock;
            let image = image.clone();
            cache.stats.hits += 1;
            return Ok(image);
        }
        cache.stats.misses += 1;
    }
    let image = if let Some(image) = decoded {
        // Source-owned rasters (notably PDF) have their own resolution policy.
        raster(image.width, image.height, image.pixels, None)
    } else {
        let image = {
            let _timing = timing::stage(timing::TimingStage::ImageDecode);
            image::load_from_memory(&encoded.expect("encoded image resource").bytes)?
        };
        if immutable_dimensions.is_some_and(|size| size != [image.width(), image.height()]) {
            return Err(PublicationError::InvalidPublication(
                "Encoded image metadata does not match its pixels".into(),
            )
            .into());
        }
        if exact {
            let _timing = timing::stage(timing::TimingStage::ImagePixels);
            let rgba = image.into_rgba8();
            raster(rgba.width(), rgba.height(), rgba.into_raw().into(), None)
        } else {
            display_raster(image, &block.href, target)
        }
    };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    // Closing/replacing a book invalidates an in-progress decode's insertion.
    if cache.generation != generation
        || cache
            .mode_generations
            .get(&owner)
            .copied()
            .unwrap_or_default()
            != mode_generation
    {
        return Ok(image);
    }
    let image = cache.insert(key, image, BUDGET);
    if cache.entries.contains_key(&key) {
        cache.owners.insert(key, owner);
        if !exact {
            cache.variants.insert(key, resource_key);
        }
    }
    Ok(image)
}

fn sufficient_detail(image: &RasterImage, target: [u32; 2]) -> bool {
    let Some(origin) = &image.origin else {
        // The full original is already retained; no larger decode is possible.
        return true;
    };
    let scale = (f64::from(target[0]) / f64::from(origin.width))
        .min(f64::from(target[1]) / f64::from(origin.height))
        .min(1.0);
    // Match the display resizer's rounded dimensions exactly;
    // rounding up would falsely reject an equally detailed retained thumbnail.
    f64::from(image.width) >= (f64::from(origin.width) * scale).round().max(1.0)
        && f64::from(image.height) >= (f64::from(origin.height) * scale).round().max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebook_publication::{Book, Metadata, PublicationId};

    #[test]
    fn immutable_source_owned_images_reuse_pixels_before_rasterizing_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Owned { book: Book, calls: AtomicUsize }
        impl BookSource for Owned {
            fn book(&self) -> &Book { &self.book }
            fn parse_section(&self, _: usize) -> Result<Section, PublicationError> { unreachable!() }
            fn resource(&self, _: &PublicationUrl) -> Result<rebook_publication::Resource, PublicationError> { panic!("source-owned pixels require no encoded resource") }
            fn raster_resource_dimensions(&self, _: &PublicationUrl) -> Result<Option<[u32; 2]>, PublicationError> { Ok(Some([4, 4])) }
            fn raster_resource(&self, _: &PublicationUrl) -> Result<Option<rebook_publication::RasterResource>, PublicationError> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                Ok(Some(rebook_publication::RasterResource {width:4,height:4,pixels:vec![255;64].into()}))
            }
        }
        let source = Owned { book: Book { id: PublicationId::new("owned-compat-cache").unwrap(), metadata:Metadata::default(), cover:None,sections:vec![],table_of_contents:vec![] }, calls:AtomicUsize::new(0) };
        let image = ImageBlock { decoration: None, href:PublicationUrl::parse("cover.svg").unwrap(),alt:String::new(),style:ImageStyle::default(),source:None,text_layer:None,ocr_text:None,formula_image:false,formula:None };
        let a = load(&source, &image, [400,600], generation()).unwrap();
        let b = load(&source, &image, [400,600], generation()).unwrap();
        assert_eq!(source.calls.load(Ordering::Relaxed),1);
        assert!(Arc::ptr_eq(&a.pixels,&b.pixels));
    }

    #[test]
    fn resident_pixels_can_be_temporarily_unavailable_to_nonblocking_lookup() {
        let owner = ("nonblocking-cache-lookup-test".to_owned(), false);
        let key = u64::MAX - 123;
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        let request = DeferredRaster {
            key,
            resource_key: key,
            owner: owner.clone(),
            generation: cache.generation,
            block: ImageBlock {
                decoration: None,
                href: PublicationUrl::parse("contention.png").unwrap(),
                alt: String::new(),
                style: ImageStyle::default(),
                source: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                text_layer: None,
            },
            generated: None,
            source_owned: false,
            target: [2, 2],
            immutable_encoded: false,
            dimensions: [2, 2],
        };
        cache.insert(key, raster(2, 2, vec![255; 16].into(), None), BUDGET);
        cache.owners.insert(key, owner.clone());
        cache.variants.insert(key, key);
        // Same-thread contention must return immediately, even with pixels
        // resident. It cannot be used as an assertion that pixels are absent.
        assert!(request.ready().is_none());
        drop(cache);
        assert!(request.ready_for_test().is_some());
        retire_publication_rasters(&owner.0, owner.1);
        assert!(request.ready_for_test().is_none());
    }

    #[test]
    fn speculation_cannot_evict_visible_pixels_or_expand_the_viewport_budget() {
        let mut cache = Cache::default();
        let owner = ("protected-book".to_owned(), false);
        for key in [1, 2] {
            cache.insert(key, raster(2, 2, vec![255; 16].into(), None), 32);
            cache.owners.insert(key, owner.clone());
            cache.variants.insert(key, key + 100);
        }
        cache.protected.insert(owner.clone(), HashSet::from([1]));
        cache.insert(3, raster(2, 2, vec![255; 16].into(), None), 32);
        assert!(cache.entries.contains_key(&1));
        assert!(!cache.entries.contains_key(&2));
        assert!(cache.entries.contains_key(&3));
        cache.owners.insert(3, owner.clone());
        cache.variants.insert(3, 103);
        cache.protected.insert(owner.clone(), HashSet::from([1, 3]));
        cache.insert(4, raster(2, 2, vec![255; 16].into(), None), 32);
        assert!(!cache.entries.contains_key(&4));
        assert_eq!(cache.stats.bytes, 32);
        // Only visible resources may exceed the soft cache limit.
        cache.owners.insert(4, owner.clone());
        cache.variants.insert(4, 104);
        cache
            .protected
            .insert(owner.clone(), HashSet::from([1, 3, 4]));
        cache.insert(4, raster(2, 2, vec![255; 16].into(), None), 32);
        assert_eq!(cache.stats.bytes, 48);
        cache.retire_view(&owner.0, owner.1);
        assert_eq!(cache.stats.bytes, 0);
        assert!(!cache.protected.contains_key(&owner));
    }

    #[test]
    fn retiring_one_view_keeps_other_views_and_books() {
        let mut cache = Cache::default();
        for (key, book, fixed) in [(1, "book", true), (2, "book", false), (3, "other", true)] {
            cache.insert(key, raster(2, 2, vec![255; 16].into(), None), 128);
            cache.owners.insert(key, (book.into(), fixed));
            cache.variants.insert(key, key + 10);
        }
        cache.retire_view("book", true);
        assert!(!cache.entries.contains_key(&1));
        assert!(cache.entries.contains_key(&2));
        assert!(cache.entries.contains_key(&3));
        assert_eq!(cache.stats.bytes, 32);
        assert_eq!(cache.stats.images, 2);
        assert_eq!(cache.mode_generations.get(&("book".into(), true)), Some(&1));
        assert!(!cache.variants.contains_key(&1));
        assert_eq!(cache.variants.len(), 2);
    }

    #[test]
    fn dpi_variants_reuse_pixels_keep_layout_and_reload_full_original() {
        struct Source {
            book: Book,
            bytes: Arc<[u8]>,
        }
        impl BookSource for Source {
            fn book(&self) -> &Book {
                &self.book
            }
            fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
                unreachable!()
            }
            fn resource(
                &self,
                href: &PublicationUrl,
            ) -> Result<rebook_publication::Resource, PublicationError> {
                Ok(rebook_publication::Resource {
                    href: href.clone(),
                    media_type: "image/png".into(),
                    bytes: self.bytes.clone(),
                })
            }
        }
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            1200,
            1800,
            image::Rgba([42, 43, 44, 255]),
        ))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
        let source = Source {
            book: Book {
                id: PublicationId::new("raster-dpi-original-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: Vec::new(),
                table_of_contents: Vec::new(),
            },
            bytes: png.into_inner().into(),
        };
        let block = ImageBlock {
            decoration: None,
            href: PublicationUrl::parse("large.png").unwrap(),
            alt: String::new(),
            style: ImageStyle::default(),
            source: None,
            ocr_text: None,
            formula_image: false,
            formula: None,
            text_layer: None,
        };
        let capture = timing::TimingScope::start().unwrap();
        let first = load(&source, &block, [512, 1024], generation()).unwrap();
        let cold = capture.finish();
        assert_eq!(cold.calls(timing::TimingStage::ImageDecode), 1);
        assert_eq!(cold.calls(timing::TimingStage::ImagePixels), 1);
        let capture = timing::TimingScope::start().unwrap();
        let repeated = load(&source, &block, [512, 1024], generation()).unwrap();
        let warm = capture.finish();
        assert_eq!(warm.calls(timing::TimingStage::ImageDecode), 0);
        assert_eq!(warm.calls(timing::TimingStage::ImagePixels), 0);
        assert!(Arc::ptr_eq(&first.pixels, &repeated.pixels));
        assert_eq!(
            first.blob.as_ref().unwrap().id(),
            repeated.blob.unwrap().id()
        );
        for target in [[384, 768], [1024, 512]] {
            let smaller = load(&source, &block, target, generation()).unwrap();
            assert!(Arc::ptr_eq(&first.pixels, &smaller.pixels));
            assert_eq!(
                first.blob.as_ref().unwrap().id(),
                smaller.blob.unwrap().id()
            );
        }
        let larger = load(&source, &block, [1024, 2048], generation()).unwrap();
        assert!(!Arc::ptr_eq(&first.pixels, &larger.pixels));
        assert!(larger.width > first.width && larger.height > first.height);
        // Exact formula pixels never use a display-size variant.
        let exact = load(
            &source,
            &ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: true,
                ..block.clone()
            },
            [384, 768],
            generation(),
        )
        .unwrap();
        assert_eq!((exact.width, exact.height), (1200, 1800));
        assert!(exact.origin.is_none());
        let mut geometry = Vec::new();
        for scale in [1.0, 2.0] {
            let layout = LayoutEngine::new()
                .layout_blocks(
                    &source,
                    &[Block::Image(block.clone())],
                    LayoutViewport::new(500, 900)
                        .unwrap()
                        .with_raster_scale(scale),
                    &ReaderStyle::default(),
                )
                .unwrap();
            let placed = layout
                .pages
                .iter()
                .flat_map(|page| &page.items)
                .find_map(|item| {
                    if let PageItem::Image(image) = item {
                        Some(image)
                    } else {
                        None
                    }
                })
                .unwrap();
            geometry.push((placed.width, placed.height));
            assert_eq!(placed.image.width, if scale == 1.0 { 512 } else { 1024 });
        }
        assert_eq!(geometry[0], geometry[1]);
        let original = load_original_raster(&source, &block.href).unwrap();
        assert_eq!((original.width, original.height), (1200, 1800));
        assert_eq!(original.pixels.len(), 1200 * 1800 * 4);
        assert_eq!(&original.pixels[..4], &[42, 43, 44, 255]);
    }

    #[test]
    fn display_variant_preserves_intrinsic_geometry() {
        let href = PublicationUrl::parse("image.png").unwrap();
        let image = display_raster(
            image::DynamicImage::new_rgba8(2000, 3000),
            &href,
            [512, 768],
        );
        assert_eq!((image.width, image.height), (512, 768));
        let origin = image.origin.unwrap();
        assert_eq!((origin.width, origin.height), (2000, 3000));
        assert_eq!(origin.href, href);
    }

    #[test]
    fn resizing_transparent_pixels_does_not_bleed_hidden_color() {
        let source = image::RgbaImage::from_fn(2, 2, |x, _| {
            if x == 0 {
                image::Rgba([255, 0, 0, 0])
            } else {
                image::Rgba([0, 0, 255, 255])
            }
        });
        let resized = display_raster(
            source.into(),
            &PublicationUrl::parse("transparent.png").unwrap(),
            [1, 1],
        );
        assert_eq!((resized.width, resized.height), (1, 1));
        assert!(resized.pixels[0] <= 1);
        assert!(resized.pixels[2] >= 254);
        assert!((127..=128).contains(&resized.pixels[3]));
    }

    #[test]
    fn display_resize_handles_grayscale_rgb_alpha_and_high_bit_depth() {
        for color in [
            image::ColorType::L8,
            image::ColorType::La8,
            image::ColorType::Rgb8,
            image::ColorType::Rgba8,
            image::ColorType::L16,
            image::ColorType::La16,
            image::ColorType::Rgb16,
            image::ColorType::Rgba16,
            image::ColorType::Rgb32F,
            image::ColorType::Rgba32F,
        ] {
            let source = image::DynamicImage::new(33, 17, color);
            let color_space = source.color_space();
            let resized = image_processing::resize(source, [16, 16], image::imageops::FilterType::Lanczos3);
            assert_eq!(resized.color(), color);
            assert_eq!(resized.color_space(), color_space);
            assert_eq!((resized.width(), resized.height()), (16, 8));
        }
        let source = image::RgbaImage::from_pixel(3, 2, image::Rgba([42, 43, 44, 128]));
        let displayed = display_raster(
            source.into(),
            &PublicationUrl::parse("small.png").unwrap(),
            [256, 256],
        );
        assert_eq!((displayed.width, displayed.height), (3, 2));
        assert!(displayed.origin.is_none());
        assert_eq!(&displayed.pixels[..4], &[42, 43, 44, 128]);
    }

    #[test]
    fn cache_budget_and_concurrent_insert_preserve_shared_identity() {
        let mut cache = Cache::default();
        let first = cache.insert(1, raster(2, 2, vec![255; 16].into(), None), 32);
        cache.variants.insert(1, 10);
        let same = cache.insert(1, raster(2, 2, vec![255; 16].into(), None), 32);
        assert!(Arc::ptr_eq(&first.pixels, &same.pixels));
        assert_eq!(first.blob.as_ref().unwrap().id(), same.blob.unwrap().id());
        cache.clock += 1;
        cache.insert(2, raster(2, 2, vec![255; 16].into(), None), 32);
        cache.clock += 1;
        cache.insert(3, raster(2, 2, vec![255; 16].into(), None), 32);
        assert_eq!(cache.stats.bytes, 32);
        assert!(!cache.entries.contains_key(&1));
        assert!(!cache.variants.contains_key(&1));
        assert_eq!(first.pixels.len(), 16);
    }

    #[test]
    fn detail_check_respects_both_dimensions_and_native_resolution() {
        let origin = Some(RasterOrigin {
            href: PublicationUrl::parse("portrait.png").unwrap(),
            width: 1200,
            height: 1800,
        });
        let small = raster(512, 768, Arc::from([]), origin);
        assert!(sufficient_detail(&small, [384, 768]));
        assert!(sufficient_detail(&small, [1024, 512]));
        assert!(!sufficient_detail(&small, [1024, 2048]));
        assert!(sufficient_detail(
            &raster(1200, 1800, Arc::from([]), None),
            [2400, 3600]
        ));
        let rounded = display_raster(
            image::DynamicImage::new_rgba8(2001, 3001),
            &PublicationUrl::parse("rounded.png").unwrap(),
            [512, 768],
        );
        assert!(sufficient_detail(&rounded, [1024, 768]));
    }
}
