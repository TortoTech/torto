//! Software compositor for egui's premultiplied sRGBA meshes. The output is a
//! top-down BGRX DIB. No native window or graphics library is required here.
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, Vertex};
use egui::{ColorImage, Pos2, TextureFilter, TextureId, TexturesDelta};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(super) struct Raster {
    pub(super) pixels: Vec<u32>,
    textures: HashMap<TextureId, Texture>,
}

struct Texture {
    image: Arc<ColorImage>,
    linear: bool,
}

impl Raster {
    pub(super) fn update(&mut self, delta: &mut TexturesDelta) -> Result<(), String> {
        for (id, changes) in delta.set.drain() {
            for change in changes {
                let ImageData::Color(image) = change.image;
                let [w, h] = image.size;
                if w == 0 || h == 0 || w.checked_mul(h) != Some(image.pixels.len()) {
                    return Err("Invalid UI texture size".into());
                }
                let linear = change.options.magnification == TextureFilter::Linear;
                if let Some([x, y]) = change.pos {
                    let texture = self
                        .textures
                        .get_mut(&id)
                        .ok_or("UI texture patch without base")?;
                    let [width, height] = texture.image.size;
                    if x.saturating_add(w) > width || y.saturating_add(h) > height {
                        return Err("UI texture patch out of bounds".into());
                    }
                    texture.linear = linear;
                    let dest = &mut Arc::make_mut(&mut texture.image).pixels;
                    for (row, src) in image.pixels.chunks_exact(w).enumerate() {
                        let start = (y + row) * width + x;
                        dest[start..start + w].copy_from_slice(src);
                    }
                } else {
                    self.textures.insert(id, Texture { image, linear });
                }
            }
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }

    pub(super) fn paint(
        &mut self,
        size: [usize; 2],
        scale: f32,
        clear: u32,
        jobs: &[ClippedPrimitive],
        page: Option<(TextureId, &Arc<ColorImage>)>,
    ) -> Result<(), String> {
        let [width, height] = size;
        let len = width.checked_mul(height).ok_or("Invalid client area")?;
        self.pixels
            .try_reserve(len.saturating_sub(self.pixels.len()))
            .map_err(|_| "CPU frame allocation failed")?;
        self.pixels.resize(len, clear);
        self.pixels.fill(clear);
        let page = page.map(|(id, image)| {
            (
                id,
                Texture {
                    image: image.clone(),
                    linear: true,
                },
            )
        });
        for job in jobs {
            let Primitive::Mesh(mesh) = &job.primitive else {
                continue;
            };
            let texture = match &page {
                Some((id, texture)) if mesh.texture_id == *id => texture,
                _ => match self.textures.get(&mesh.texture_id) {
                    Some(texture) => texture,
                    None => continue,
                },
            };
            let limit = |point: Pos2| {
                [
                    ((point.x * scale).round() as usize).min(width),
                    ((point.y * scale).round() as usize).min(height),
                ]
            };
            let min = limit(job.clip_rect.min);
            let max = limit(job.clip_rect.max);
            if min[0] >= max[0] || min[1] >= max[1] {
                continue;
            }
            for &[a, b, c] in mesh.indices.as_chunks::<3>().0 {
                let vertices = [a, b, c].map(|i| mesh.vertices[i as usize]);
                let mut points = vertices.map(|v| Point::new(v, scale, texture.image.size));
                points.sort_unstable_by(|a, b| a.y.total_cmp(&b.y));
                let [a, b, c] = points;
                // Half-open spans at pixel centres ensure adjoining triangles
                // share an edge without double blending translucent pixels.
                let first = boundary(a.y).max(min[1]);
                let last = boundary(c.y).min(max[1]);
                for y in first..last {
                    let cy = y as f32 + 0.5;
                    let mut l = a.at_y(c, cy);
                    let mut r = if cy < b.y {
                        a.at_y(b, cy)
                    } else {
                        b.at_y(c, cy)
                    };
                    if l.x > r.x {
                        std::mem::swap(&mut l, &mut r);
                    }
                    let left = boundary(l.x).max(min[0]);
                    let right = boundary(r.x).min(max[0]);
                    if left >= right {
                        continue;
                    }
                    let span = &mut self.pixels[y * width + left..y * width + right];
                    texture.paint_span(span, left, l, r);
                }
            }
        }
        Ok(())
    }
}

fn boundary(x: f32) -> usize {
    (x - 0.5).ceil() as usize
}

#[derive(Clone, Copy)]
struct Point {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    color: [f32; 4],
}

fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

impl Point {
    fn new(v: Vertex, scale: f32, size: [usize; 2]) -> Self {
        Self {
            x: v.pos.x * scale,
            y: v.pos.y * scale,
            u: v.uv.x * size[0] as f32 - 0.5,
            v: v.uv.y * size[1] as f32 - 0.5,
            color: v.color.to_array().map(f32::from),
        }
    }
    fn at_y(self, b: Self, y: f32) -> Self {
        let t = (y - self.y) / (b.y - self.y);
        Self {
            x: self.x + (b.x - self.x) * t,
            y,
            u: self.u + (b.u - self.u) * t,
            v: self.v + (b.v - self.v) * t,
            color: lerp(self.color, b.color, t),
        }
    }
}

impl Texture {
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let [width, height] = self.image.size;
        let x = u.clamp(0., (width - 1) as f32);
        let y = v.clamp(0., (height - 1) as f32);
        let read = |i: usize, j: usize| self.image.pixels[j * width + i].to_array().map(f32::from);
        if !self.linear {
            return read(x.round() as usize, y.round() as usize);
        }
        let i = x as usize;
        let j = y as usize;
        let x1 = (i + 1).min(width - 1);
        let y1 = (j + 1).min(height - 1);
        let tx = x - i as f32;
        lerp(
            lerp(read(i, j), read(x1, j), tx),
            lerp(read(i, y1), read(x1, y1), tx),
            y - j as f32,
        )
    }

    fn paint_span(&self, span: &mut [u32], left: usize, l: Point, r: Point) {
        let tint = |color: [f32; 4], sample: [f32; 4]| -> [u8; 4] {
            std::array::from_fn(|i| (color[i] * sample[i] * (1. / 255.) + 0.5) as u8)
        };
        // Most of a frame is solid backgrounds or a 1:1, opaque page image.
        if l.u == r.u && l.v == r.v && l.color == r.color {
            let src = tint(l.color, self.sample(l.u, l.v));
            if src[3] == 255 {
                span.fill(bgr(src));
            } else {
                for dst in span {
                    blend(dst, src);
                }
            }
            return;
        }
        let inv = 1. / (r.x - l.x);
        let offset = left as f32 + 0.5 - l.x;
        let u = l.u + offset * (r.u - l.u) * inv;
        if l.color == [255.; 4]
            && r.color == l.color
            && (l.v - r.v).abs() < 0.001
            && (l.v - l.v.round()).abs() < 0.001
            && (u - u.round()).abs() < 0.001
            && ((r.u - l.u) - (r.x - l.x)).abs() < 0.001
            && u >= -0.001
            && l.v >= -0.001
        {
            let x = u.round() as usize;
            let y = l.v.round() as usize;
            let [width, height] = self.image.size;
            if x.saturating_add(span.len()) <= width && y < height {
                for (dst, src) in span.iter_mut().zip(&self.image.pixels[y * width + x..]) {
                    blend(dst, src.to_array());
                }
                return;
            }
        }
        for (i, dst) in span.iter_mut().enumerate() {
            let t = (offset + i as f32) * inv;
            let src = self.sample(l.u + (r.u - l.u) * t, l.v + (r.v - l.v) * t);
            blend(dst, tint(lerp(l.color, r.color, t), src));
        }
    }
}

fn bgr([r, g, b, _]: [u8; 4]) -> u32 {
    u32::from_le_bytes([b, g, r, 255])
}

fn blend(dst: &mut u32, src: [u8; 4]) {
    if src[3] == 255 {
        *dst = bgr(src);
        return;
    }
    let inv = 255 - u16::from(src[3]);
    let [b, g, r, _] = dst.to_le_bytes();
    let over = |s: u8, d: u8| s.saturating_add(((u16::from(d) * inv + 127) / 255) as u8);
    *dst = bgr([over(src[0], r), over(src[1], g), over(src[2], b), 255]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Mesh, Rect, TextureOptions, epaint::ImageDelta, pos2, vec2};

    fn quad(id: TextureId, clip_rect: Rect) -> ClippedPrimitive {
        let mut mesh = Mesh::with_texture(id);
        mesh.add_rect_with_uv(
            Rect::from_min_size(Pos2::ZERO, vec2(4., 4.)),
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            Color32::WHITE,
        );
        ClippedPrimitive {
            clip_rect,
            primitive: Primitive::Mesh(mesh),
        }
    }

    #[test]
    fn translucent_quad_blends_once_even_on_diagonal_and_respects_clip() {
        let id = TextureId::User(1);
        let mut raster = Raster::default();
        let image = Arc::new(ColorImage::filled(
            [4, 4],
            Color32::from_rgba_premultiplied(128, 0, 0, 128),
        ));
        let clip = Rect::from_min_max(pos2(1., 1.), pos2(3., 3.));
        raster
            .paint(
                [8, 8],
                2.,
                0xff0000ff,
                &[quad(id, clip)],
                Some((id, &image)),
            )
            .unwrap();
        for (i, px) in raster.pixels.iter().enumerate() {
            let inside = (2..6).contains(&(i % 8)) && (2..6).contains(&(i / 8));
            assert_eq!(*px, if inside { 0xff80007f } else { 0xff0000ff });
        }
    }

    #[test]
    fn font_atlas_patch_updates_only_requested_pixels_then_frees() {
        let id = TextureId::Managed(0);
        let mut raster = Raster::default();
        let mut changes = TexturesDelta::default();
        changes.push(
            id,
            ImageDelta::full(
                ColorImage::filled([4, 4], Color32::WHITE),
                TextureOptions::LINEAR,
            ),
        );
        changes.push(
            id,
            ImageDelta::partial(
                [1, 2],
                ColorImage::filled([2, 1], Color32::GREEN),
                TextureOptions::LINEAR,
            ),
        );
        raster.update(&mut changes).unwrap();
        let jobs = [quad(id, Rect::EVERYTHING)];
        raster.paint([4, 4], 1., 0, &jobs, None).unwrap();
        assert_eq!(
            &raster.pixels[8..12],
            &[0xffffffff, 0xff00ff00, 0xff00ff00, 0xffffffff]
        );
        raster.remove(id);
        raster.paint([4, 4], 1., 0, &jobs, None).unwrap();
        assert_eq!(raster.pixels, vec![0; 16]);
    }
}
