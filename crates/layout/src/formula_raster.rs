//! Formula geometry is independent of pixel preparation. The interactive
//! reader schedules these rasters through the same bounded queue as images.
use super::*;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};

const GEOMETRY_BUDGET: usize = 8 * 1024 * 1024;
const GEOMETRY_ENTRIES: usize = 512;
const PADDING: f32 = 1.5;
const SCALE: f32 = 2.0;

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    source: rebook_publication::MathSource,
    fonts: Vec<(u64, u32)>,
    language: Option<String>,
    size: u32,
    color: [u8; 4],
    display: bool,
}

struct Geometry {
    svg: Arc<str>,
    width: f32,
    height: f32,
    descent: f32,
    size: f32,
}
#[derive(Default)]
struct GeometryCache {
    entries: HashMap<Key, (Result<Arc<Geometry>, String>, u64, usize)>,
    bytes: usize,
    clock: u64,
}
static GEOMETRY: LazyLock<Mutex<GeometryCache>> =
    LazyLock::new(|| Mutex::new(GeometryCache::default()));

#[derive(Clone, Copy, Default)]
pub(super) struct Fonts<'a> {
    pub active: &'a [rebook_math::math::TextFont],
    pub language: Option<&'a str>,
    pub writing_system: WritingSystem,
}

impl<'a> Fonts<'a> {
    fn select(self, typography: &ReaderTypography) -> Vec<&'a rebook_math::math::TextFont> {
        let mut selected = Vec::new();
        let cjk = if self.writing_system == WritingSystem::Cjk {
            &typography.default_cjk_font
        } else {
            typography.latin_cjk_font.as_ref().unwrap_or(&typography.default_cjk_font)
        };
        for name in [cjk.as_str(), typography.default_western_family()] {
            for font in self.active.iter().filter(|font| font.family.eq_ignore_ascii_case(name)) {
                if !selected.iter().any(|other: &&rebook_math::math::TextFont| {
                    other.data.id() == font.data.id() && other.index == font.index
                }) {
                    selected.push(font);
                }
            }
        }
        selected
    }

    pub(super) fn render(
        self, source: &rebook_publication::MathSource, size: f32, color: &str, display: bool,
        typography: &ReaderTypography,
    ) -> Result<rebook_math::math::MathResult, String> {
        rebook_math::math::render_source(source, size, color, display, &self.select(typography), self.language)
    }
}

fn geometry(
    run: &MathRun,
    typography: &ReaderTypography,
    color: Rgba,
    fonts: Fonts<'_>,
) -> Result<Arc<Geometry>, String> {
    let _timing = timing::stage(timing::TimingStage::FormulaLayout);
    let size = (typography.font_size
        * run.size_scale.clamp(0.5, 3.0)
        * if run.display { 1.12 } else { 1.0 })
    .max(typography.minimum_font_size);
    let active = fonts.select(typography);
    let key = Key {
        source: run.source.clone(),
        fonts: active.iter().map(|font| (font.data.id(), font.index)).collect(),
        language: fonts.language.map(str::to_owned),
        size: size.to_bits(),
        color: [color.red, color.green, color.blue, color.alpha],
        display: run.display,
    };
    {
        let mut cache = GEOMETRY.lock().unwrap_or_else(|e| e.into_inner());
        cache.clock = cache.clock.wrapping_add(1);
        let clock = cache.clock;
        if let Some((result, tick, _)) = cache.entries.get_mut(&key) {
            *tick = clock;
            return result.clone();
        }
    }
    let result = rebook_math::math::render_source(&run.source, size,
        &format!("#{:02x}{:02x}{:02x}{:02x}", color.red, color.green, color.blue, color.alpha),
        run.display, &active, fonts.language)
        .map(|rendered| {
            let width = (rendered.width + PADDING * 2.0).max(1.0);
            let height = (rendered.ascent + rendered.descent + PADDING * 2.0).max(1.0);
            Arc::new(Geometry {
                svg: rendered.svg(PADDING).into(),
                width, height, descent: rendered.descent, size,
            })
        });
    let bytes = key.source.source_bytes() + key.fonts.len() * 16
        + key.language.as_ref().map_or(0, String::len)
        + result.as_ref().map_or_else(|e| e.len(), |g| g.svg.len()) + 128;
    let mut cache = GEOMETRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((existing, _, _)) = cache.entries.get(&key) {
        return existing.clone();
    }
    if bytes <= GEOMETRY_BUDGET {
        while cache.bytes + bytes > GEOMETRY_BUDGET || cache.entries.len() >= GEOMETRY_ENTRIES {
            let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, (_, tick, _))| *tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((_, _, size)) = cache.entries.remove(&oldest) {
                cache.bytes -= size;
            }
        }
        let tick = cache.clock;
        cache.bytes += bytes;
        cache.entries.insert(key, (result.clone(), tick, bytes));
    }
    result
}

pub(super) struct PreparedFormula {
    pub image: RasterImage,
    pub width: f32,
    pub height: f32,
    geometry: Arc<Geometry>,
}
impl PreparedFormula {
    pub fn vertical_metrics(&self, height: f32) -> (f32, f32) {
        let ratio = height / self.geometry.height;
        let below = (self.geometry.descent + PADDING) * ratio;
        let above = (height - below).max(self.geometry.size * 0.8);
        let box_height = (above + below.max(self.geometry.size * 0.2)).max(height);
        (box_height, box_height - height + below)
    }
    pub fn into_tuple(self) -> (RasterImage, f32, f32) {
        (self.image, self.width, self.height)
    }
}

struct FormulaTask {
    geometry: Arc<Geometry>,
    dimensions: [u32; 2],
    fonts: Arc<resvg::usvg::fontdb::Database>,
    family: String,
}
impl std::fmt::Debug for FormulaTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormulaTask")
            .field("dimensions", &self.dimensions)
            .finish()
    }
}
impl raster_cache::RasterTask for FormulaTask {
    fn render(&self) -> Result<RasterImage, LayoutError> {
        let _timing = timing::stage(timing::TimingStage::FormulaRaster);
        let options = resvg::usvg::Options {
            fontdb: self.fonts.clone(),
            font_family: self.family.clone(),
            ..Default::default()
        };
        let tree = resvg::usvg::Tree::from_data(self.geometry.svg.as_bytes(), &options)
            .map_err(|e| PublicationError::InvalidPublication(e.to_string()))?;
        let mut pixmap = resvg::tiny_skia::Pixmap::new(self.dimensions[0], self.dimensions[1])
            .ok_or_else(|| {
                PublicationError::InvalidPublication("Formula raster is too large".into())
            })?;
        resvg::render(
            &tree,
            resvg::usvg::Transform::from_scale(
                self.dimensions[0] as f32 / self.geometry.width,
                self.dimensions[1] as f32 / self.geometry.height,
            ),
            &mut pixmap.as_mut(),
        );
        Ok(RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: self.dimensions[0],
            height: self.dimensions[1],
            pixels: pixmap.take().into(),
        })
    }
}

#[derive(Clone)]
pub(super) struct Placement {
    pub image: RasterImage,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl std::fmt::Debug for Placement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Placement")
            .field("bounds", &[self.x, self.y, self.width, self.height])
            .field("pixels", &[self.image.width, self.image.height])
            .finish()
    }
}

#[derive(Debug)]
struct CompositeTask {
    dimensions: [u32; 2],
    layers: Vec<Placement>,
}
impl raster_cache::RasterTask for CompositeTask {
    fn render(&self) -> Result<RasterImage, LayoutError> {
        use resvg::tiny_skia::{IntSize, Pixmap, PixmapPaint, Transform};
        let error =
            || PublicationError::InvalidPublication("Invalid formula composite dimensions".into());
        let mut canvas = Pixmap::new(self.dimensions[0], self.dimensions[1]).ok_or_else(error)?;
        for layer in &self.layers {
            let image = if let Some(request) = &layer.image.deferred {
                request.render_generated()?
            } else {
                layer.image.clone()
            };
            let pixels = Pixmap::from_vec(
                image.pixels.to_vec(),
                IntSize::from_wh(image.width, image.height).ok_or_else(error)?,
            )
            .ok_or_else(error)?;
            canvas.draw_pixmap(
                0,
                0,
                pixels.as_ref(),
                &PixmapPaint::default(),
                Transform::from_scale(
                    layer.width * SCALE / image.width as f32,
                    layer.height * SCALE / image.height as f32,
                )
                .post_translate(layer.x * SCALE, layer.y * SCALE),
                None,
            );
        }
        Ok(RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: canvas.width(),
            height: canvas.height(),
            pixels: canvas.take().into(),
        })
    }
}

pub(super) fn compose(width: f32, height: f32, layers: Vec<Placement>) -> Option<RasterImage> {
    let dimensions = [
        (width * SCALE).ceil().max(1.0) as u32,
        (height * SCALE).ceil().max(1.0) as u32,
    ];
    let deferred = layers.iter().find_map(|l| l.image.deferred.clone());
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for layer in &layers {
        if let Some(request) = &layer.image.deferred {
            request.key().hash(&mut hash);
        } else {
            layer.image.pixels.hash(&mut hash);
        }
        for value in [layer.x, layer.y, layer.width, layer.height] {
            value.to_bits().hash(&mut hash);
        }
    }
    let task = Arc::new(CompositeTask { dimensions, layers });
    if let Some(request) = deferred {
        Some(request.with_generated(hash.finish(), dimensions, task))
    } else {
        use raster_cache::RasterTask as _;
        task.render().ok()
    }
}

pub(super) fn prepare(
    run: &MathRun,
    typography: &ReaderTypography,
    color: Rgba,
    available_width: f32,
    fonts: Fonts<'_>,
    deferred: Option<(&dyn BookSource, u64)>,
) -> Result<PreparedFormula, String> {
    let geometry = geometry(run, typography, color, fonts)?;
    let scale = (available_width / geometry.width).min(1.0);
    let width = (geometry.width * scale).max(1.0);
    let height = (geometry.height * scale).max(1.0);
    let raster_scale = SCALE
        .min(4096.0 / width.max(height))
        .min((4_194_304.0 / (width * height)).sqrt());
    let dimensions = [
        (width * raster_scale).ceil().max(1.0) as u32,
        (height * raster_scale).ceil().max(1.0) as u32,
    ];
    // Generated formulas carry paths. Their deferred rasters have no need
    // to retain any reader-session or system font backing.
    static EMPTY_FONTS: LazyLock<Arc<resvg::usvg::fontdb::Database>> = LazyLock::new(Arc::default);
    let task = Arc::new(FormulaTask {
        geometry: geometry.clone(),
        dimensions,
        fonts: EMPTY_FONTS.clone(),
        family: String::new(),
    });
    let image = if let Some((source, generation)) = deferred {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        geometry.svg.hash(&mut hash);

        raster_cache::prepare_generated(source, hash.finish(), dimensions, task, generation)
    } else {
        // The task does not access the source for embedded formula SVGs.
        use raster_cache::RasterTask as _;
        task.render().map_err(|e| e.to_string())?
    };
    Ok(PreparedFormula {
        image,
        width,
        height,
        geometry,
    })
}

pub(super) fn prepare_svg(
    svg: String,
    width: f32,
    height: f32,
    options: &resvg::usvg::Options<'_>,
    deferred: Option<(&dyn BookSource, u64)>,
) -> Result<RasterImage, String> {
    let dimensions = [
        (width * SCALE).ceil().max(1.0) as u32,
        (height * SCALE).ceil().max(1.0) as u32,
    ];
    if dimensions[0] > 8192 || dimensions[1] > 16384 {
        return Err("Formula notes are too large".into());
    }
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    svg.hash(&mut hash);
    options.font_family.hash(&mut hash);
    (Arc::as_ptr(&options.fontdb) as usize).hash(&mut hash);
    let task = Arc::new(FormulaTask {
        geometry: Arc::new(Geometry {
            svg: svg.into(),
            width,
            height,
            descent: 0.0,
            size: 0.0,
        }),
        dimensions,
        fonts: options.fontdb.clone(),
        family: options.font_family.clone(),
    });
    if let Some((source, generation)) = deferred {
        Ok(raster_cache::prepare_generated(
            source,
            hash.finish(),
            dimensions,
            task,
            generation,
        ))
    } else {
        use raster_cache::RasterTask as _;
        task.render().map_err(|e| e.to_string())
    }
}
