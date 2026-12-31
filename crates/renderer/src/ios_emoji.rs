//! iOS stores Apple Color Emoji in sbix as "emjc". The software renderer
//! only decodes PNG strikes. Let Core Text rasterize the already shaped glyphs
//! so the reader's line breaks, source ranges and selection geometry stay intact.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Mutex;

use anyrender::PaintScene;
use core_graphics::base::kCGImageAlphaPremultipliedLast;
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::CGContext;
use core_graphics::geometry::CGPoint;
use core_text::font::new_from_name;
use core_text::font_descriptor::kCTFontOrientationHorizontal;
use kurbo::Affine;
use parley::FontData;
use peniko::{Blob, Color, ImageAlphaType, ImageBrush, ImageData, ImageFormat};
use read_fonts::{FontRef, TableProvider, types::NameId};

use super::GlyphCommand;

const FACE: &str = "AppleColorEmoji";
const CACHE_BYTES: usize = 2 * 1024 * 1024;
const CACHE_ENTRIES: usize = 128;
const FACE_ENTRIES: usize = 16;
type FaceKey = (u64, u32);

pub(super) fn is_apple_emoji(font: &FontData) -> bool {
    // Cache only blob identities, never the (large) system font itself.
    thread_local! {
        static FACES: RefCell<VecDeque<(FaceKey, bool)>> = const { RefCell::new(VecDeque::new()) };
    }
    FACES.with_borrow_mut(|faces| {
        let key = (font.data.id(), font.index);
        if let Some((_, result)) = faces.iter().find(|(id, _)| *id == key) {
            return *result;
        }
        let matches = matches_face(font);
        faces.truncate(FACE_ENTRIES - 1);
        faces.push_front((key, matches));
        matches
    })
}

fn matches_face(font: &FontData) -> bool {
    let Ok(face) = FontRef::from_index(font.data.as_ref(), font.index) else {
        return false;
    };
    if face.sbix().is_err() {
        return false;
    }
    let Ok(names) = face.name() else { return false };
    names.name_record().iter().any(|record| {
        record.name_id() == NameId::POSTSCRIPT_NAME
            && record
                .string(names.string_data())
                .is_ok_and(|s| s.chars().eq(FACE.chars()))
    })
}

#[derive(Clone)]
struct Bitmap {
    image: ImageData,
    // Top left in physical pixels relative to the glyph baseline, y down.
    offset: (f64, f64),
}

fn rasterize(id: u16, size: u16) -> Option<Bitmap> {
    let font = new_from_name(FACE, f64::from(size)).ok()?;
    if font.postscript_name() != FACE
        || id == 0
        || usize::from(id) >= usize::try_from(font.glyph_count()).ok()?
    {
        return None;
    }
    let rect = font.get_bounding_rects_for_glyphs(kCTFontOrientationHorizontal, &[id]);
    if !(rect.size.width > 0.0 && rect.size.height > 0.0) {
        return None;
    }
    // Round outwards, leaving a transparent pixel for filtering on each side.
    let x = rect.origin.x.floor() - 1.0;
    let y = rect.origin.y.floor() - 1.0;
    let width = (rect.origin.x + rect.size.width).ceil() - x + 1.0;
    let height = (rect.origin.y + rect.size.height).ceil() - y + 1.0;
    if !(1.0..=512.0).contains(&width) || !(1.0..=512.0).contains(&height) {
        return None;
    }
    let mut context = CGContext::create_bitmap_context(
        None,
        width as usize,
        height as usize,
        8,
        width as usize * 4,
        &CGColorSpace::create_device_rgb(),
        kCGImageAlphaPremultipliedLast,
    );
    font.draw_glyphs(&[id], &[CGPoint::new(-x, -y)], context.clone());
    let pixels = context.data();
    if !pixels.chunks_exact(4).any(|p| p[3] != 0) {
        return None;
    }
    Some(Bitmap {
        image: ImageData {
            data: Blob::new(std::sync::Arc::new(pixels.to_vec())),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
            width: width as u32,
            height: height as u32,
        },
        offset: (x, -y - height),
    })
}

struct Cache {
    bytes: usize,
    entries: VecDeque<((u16, u16), Option<Bitmap>)>,
}

fn bitmap(id: u32, size: u16) -> Option<Bitmap> {
    static CACHE: Mutex<Cache> = Mutex::new(Cache {
        bytes: 0,
        entries: VecDeque::new(),
    });
    let key = (u16::try_from(id).ok()?, size);
    {
        let mut cache = CACHE.lock().ok()?;
        if let Some(index) = cache.entries.iter().position(|(k, _)| *k == key) {
            let entry = cache.entries.remove(index)?;
            let value = entry.1.clone();
            cache.entries.push_front(entry);
            return value;
        }
    }
    // Both preview and page workers can be painting. Never lock across Core Text.
    let value = rasterize(key.0, size);
    let bytes = |item: &Option<Bitmap>| item.as_ref().map_or(0, |b| b.image.data.len());
    let mut cache = CACHE.lock().ok()?;
    if !cache.entries.iter().any(|(k, _)| *k == key) {
        cache.bytes += bytes(&value);
        cache.entries.push_front((key, value.clone()));
        while cache.bytes > CACHE_BYTES || cache.entries.len() > CACHE_ENTRIES {
            let (_, oldest) = cache.entries.pop_back()?;
            cache.bytes -= bytes(&oldest);
        }
    }
    value
}

impl GlyphCommand {
    pub(super) fn paint_ios_emoji(&self, scene: &mut impl PaintScene, page: Affine, color: Color) {
        let transform = page * self.transform;
        let glyph_transform = self.glyph_transform.unwrap_or_default();
        let em = f64::from(self.font_size);
        let size = (em * (transform * glyph_transform).spectral_norm())
            .ceil()
            .clamp(1., 256.) as u16;
        for glyph in self.glyphs.iter() {
            let Some(bitmap) = bitmap(glyph.id, size) else {
                self.paint_glyphs(scene, page, color, std::slice::from_ref(glyph));
                continue;
            };
            let position = Affine::translate((f64::from(glyph.x), f64::from(glyph.y)));
            scene.draw_image(
                ImageBrush::new(bitmap.image)
                    .with_alpha(color.components[3])
                    .as_ref(),
                transform
                    * position
                    * glyph_transform
                    * Affine::scale(em / f64::from(size))
                    * Affine::translate(bitmap.offset),
            );
        }
    }
}
