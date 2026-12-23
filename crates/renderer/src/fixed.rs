//! Static CSS paint order must survive lazy image delivery. Replaying all
//! commands in one layer keeps text below and above overlapping images.
use super::*;
use rebook_layout::fixed::{Canvas, Paint};

#[derive(Clone)]
pub(super) struct State {
    transform: Affine,
    pub(super) clips: Arc<[(Affine, Rect)]>,
}

pub(super) fn compile(canvas: &Canvas, commands: &mut Vec<DisplayCommand>) -> Vec<State> {
    let mut states = Vec::new();
    for draw in &canvas.draws {
        let mut transform = draw.transform;
        match &draw.paint {
            Paint::Fill(rect, ink) => commands.push(DisplayCommand::FillRect(FillRectCommand {
                rect: *rect,
                color: color(*ink),
            })),
            Paint::Text(layout, ink) => {
                for line in layout.lines() {
                    for item in line.items() {
                        let parley::layout::PositionedLayoutItem::GlyphRun(g) = item else {
                            continue;
                        };
                        let run = g.run();
                        let synthesis = run.synthesis();
                        let glyphs = g
                            .positioned_glyphs()
                            .map(|p| Glyph {
                                id: p.id,
                                x: p.x,
                                y: p.y,
                            })
                            .collect::<Vec<_>>()
                            .into();
                        commands.push(DisplayCommand::Glyphs(GlyphCommand {
                            font: run.font().clone(),
                            font_size: run.font_size(),
                            normalized_coords: run
                                .normalized_coords()
                                .iter()
                                .map(|c| c.to_bits())
                                .collect::<Vec<_>>()
                                .into(),
                            embolden: synthetic_embolden(synthesis.embolden(), run.font_size()),
                            color: color(*ink),
                            transform: Affine::IDENTITY,
                            glyph_transform: synthesis
                                .skew()
                                .map(|angle| Affine::skew(f64::from(angle.to_radians().tan()), 0.)),
                            glyphs,
                            source_owner: None,
                            is_accent_link: false,
                        }));
                    }
                }
            }
            Paint::Image(r, rect, interactive) => {
                let data = ImageData {
                    data: r
                        .blob
                        .clone()
                        .unwrap_or_else(|| Blob::new(Arc::new(r.pixels.clone()))),
                    format: ImageFormat::Rgba8,
                    alpha_type: ImageAlphaType::Alpha,
                    width: r.width,
                    height: r.height,
                };
                let bounds = draw
                    .clips
                    .iter()
                    .fold(transform.transform_rect_bbox(*rect), |bounds, (m, clip)| {
                        bounds.intersect(m.transform_rect_bbox(*clip))
                    });
                commands.push(DisplayCommand::Image(ImageCommand {
                    clip: None,
                    origin: r.origin.clone(),
                    formula: None,
                    image: ImageBrush::new(data),
                    grayscale: Default::default(),
                    deferred: r.deferred.clone(),
                    transform: transform
                        * Affine::translate((rect.x0, rect.y0))
                        * Affine::scale_non_uniform(
                            rect.width() / r.width.max(1) as f64,
                            rect.height() / r.height.max(1) as f64,
                        ),
                    bounds,
                    width: r.width,
                    height: r.height,
                    pixels: r.pixels.clone(),
                    interactive: *interactive,
                    source: None,
                }));
                transform = Affine::IDENTITY;
            }
        }
        states.resize(
            commands.len(),
            State {
                transform,
                clips: draw.clips.clone().into(),
            },
        );
    }
    states
}

impl PageDisplayList {
    pub(super) fn paint_fixed(
        &self,
        scene: &mut impl PaintScene,
        outer: Affine,
        clip: Option<Rect>,
        mut resolve: impl FnMut(&rebook_layout::DeferredRaster) -> Option<rebook_layout::RasterImage>,
    ) -> Vec<ImageData> {
        let mut images = Vec::new();
        // Keep the page clip and common ancestor clips across adjacent runs.
        let mut active: &[(Affine, Rect)] = &[];
        for (command, state) in self.commands.iter().zip(&self.fixed) {
            if let DisplayCommand::Image(image) = command
                && clip.is_some_and(|c| c.intersect(image.bounds).is_zero_area())
            {
                continue;
            }
            let common = active
                .iter()
                .zip(state.clips.iter())
                .take_while(|(a, b)| a == b)
                .count();
            for _ in common..active.len() {
                scene.pop_layer();
            }
            for (m, r) in &state.clips[common..] {
                scene.push_clip_layer(Fill::NonZero, outer * *m, r)
            }
            active = &state.clips;
            let matrix = outer * state.transform;
            if let DisplayCommand::Image(image) = command {
                let data = match &image.deferred {
                    Some(request) => resolve(request).and_then(ImageCommand::raster_data),
                    None => image.ready_data(),
                };
                if let Some(data) = data {
                    images.push(image.paint_data(scene, matrix, data))
                }
            } else {
                command.paint(scene, matrix)
            }
        }
        for _ in active {
            scene.pop_layer();
        }
        images
    }
}

fn corners(r: Rect) -> [Point; 4] {
    [
        Point::new(r.x0, r.y0),
        Point::new(r.x1, r.y0),
        Point::new(r.x1, r.y1),
        Point::new(r.x0, r.y1),
    ]
}

// Intersect a convex glyph quad with a clip in the clip's own coordinate space.
fn clip_polygon(mut points: Vec<Point>, m: Affine, r: Rect) -> Vec<Point> {
    let inverse = m.inverse();
    for p in &mut points {
        *p = inverse * *p;
    }
    for (axis, edge, sign) in [
        (true, r.x0, 1.),
        (true, r.x1, -1.),
        (false, r.y0, 1.),
        (false, r.y1, -1.),
    ] {
        let distance = |p: Point| ((if axis { p.x } else { p.y }) - edge) * sign;
        let Some(mut prev) = points.last().copied() else {
            break;
        };
        let mut next = Vec::with_capacity(points.len() + 1);
        for p in points {
            let (a, b) = (distance(prev), distance(p));
            if (a >= 0.) != (b >= 0.) {
                next.push(prev.lerp(p, a / (a - b)));
            }
            if b >= 0. {
                next.push(p)
            }
            prev = p;
        }
        points = next;
    }
    for p in &mut points {
        *p = m * *p;
    }
    points
}

impl FixedTextSpan {
    pub(super) fn contains(&self, p: Point) -> bool {
        self.rect.contains(p)
            && self.shape.as_ref().is_none_or(|points| {
                points
                    .iter()
                    .zip(points.iter().cycle().skip(1))
                    .all(|(&a, &b)| (b - a).cross(p - a) >= -1e-7)
            })
    }
}

pub(super) fn regions(canvas: &Canvas, output: &mut Vec<TextRegion>) {
    let mut groups: Vec<Vec<FixedTextSpan>> = vec![vec![]; canvas.paragraphs.len()];
    let mut truncated = vec![false; groups.len()];
    for draw in &canvas.draws {
        let (Paint::Text(layout, _), Some(offset)) = (&draw.paint, draw.offset) else {
            continue;
        };
        let paragraph = &canvas.paragraphs[offset.paragraph];
        let text = paragraph.translation.as_ref().unwrap_or(&paragraph.text);
        // A single source scalar may expand into multiple capital letters.
        // Map the displayed UTF-8 bytes back to the complete source scalar.
        let source = &text[offset.byte..offset.byte + offset.len];
        let uppercase = (offset.uppercase && !source.is_ascii()).then(|| {
            source
                .char_indices()
                .flat_map(|(i, ch)| {
                    let len: usize = ch.to_uppercase().map(char::len_utf8).sum();
                    let start = offset.byte + i;
                    std::iter::repeat_n(start..start + ch.len_utf8(), len)
                })
                .collect::<Vec<_>>()
        });
        let matrix = draw.transform;
        truncated[offset.paragraph] |= draw.truncated;
        let rotated = |m: Affine| {
            let [_, b, c, ..] = m.as_coeffs();
            b.abs() + c.abs() > 1e-8
        };
        let complex = rotated(matrix) || draw.clips.iter().any(|(m, _)| rotated(*m));
        let clip = draw.clips.iter().fold(canvas.bounds, |r, (m, c)| {
            r.intersect(m.transform_rect_bbox(*c))
        });
        let [a, b, ..] = matrix.as_coeffs();
        for line in layout.lines() {
            let metrics = line.metrics();
            let mut x = metrics.offset;
            for run in line.runs() {
                let direction = Vec2::new(a, b) * if run.is_rtl() { -1. } else { 1. };
                for cluster in run.visual_clusters() {
                    let left = x;
                    x += cluster.advance();
                    let local = Rect::new(
                        left.into(),
                        metrics.block_min_coord.into(),
                        x.into(),
                        metrics.block_max_coord.into(),
                    );
                    let mut rect = matrix.transform_rect_bbox(local).intersect(clip);
                    if rect.is_zero_area() {
                        continue;
                    }
                    let shape = if complex {
                        let mut poly = corners(local).map(|p| matrix * p).to_vec();
                        if matrix.determinant() < 0. {
                            poly.reverse()
                        }
                        for (m, r) in &draw.clips {
                            poly = clip_polygon(poly, *m, *r);
                        }
                        if poly.len() < 3 {
                            continue;
                        }
                        rect = poly
                            .iter()
                            .skip(1)
                            .fold(Rect::from_points(poly[0], poly[0]), |r, &p| r.union_pt(p));
                        if rect.is_zero_area() {
                            continue;
                        }
                        Some(poly.into())
                    } else {
                        None
                    };
                    let range = cluster.text_range();
                    let at = |n: usize| floor_char_boundary(text, offset.byte + n.min(offset.len));
                    let byte_range = if paragraph.translation.is_some() {
                        0..text.len()
                    } else if let Some(map) = &uppercase {
                        let Some(first) = map.get(range.start) else {
                            continue;
                        };
                        let Some(last) = map.get(range.end.saturating_sub(1)) else {
                            continue;
                        };
                        first.start..last.end
                    } else {
                        let start = at(range.start);
                        let end = at(range.end);
                        if end <= start {
                            continue;
                        }
                        start..end
                    };
                    groups[offset.paragraph].push(FixedTextSpan {
                        byte_range,
                        rect,
                        shape,
                        direction,
                    });
                }
            }
        }
    }
    for ((p, mut spans), truncated) in canvas.paragraphs.iter().zip(groups).zip(truncated) {
        if spans.is_empty() {
            continue;
        }
        spans.sort_by_key(|s| s.byte_range.start);
        output.push(TextRegion::Fixed(FixedTextRegion {
            text: p.translation.as_ref().unwrap_or(&p.text).clone(),
            source: p.source.clone(),
            spans: spans.into(),
            translated: p.translation.is_some(),
            truncated,
        }));
    }
}

pub(super) fn pdf_overflow(
    placement: &TextPlacement,
    full: &Arc<str>,
    output: &mut Vec<TextRegion>,
) {
    let Some(source) = &placement.source else {
        return;
    };
    let spans: Vec<_> = shaped_text_regions(placement)
        .flat_map(|r| r.selection_rects(r.selectable_byte_range()))
        .map(|rect| FixedTextSpan {
            byte_range: 0..full.len(),
            rect,
            shape: None,
            direction: Vec2::ZERO,
        })
        .collect();
    if !spans.is_empty() {
        output.push(TextRegion::Fixed(FixedTextRegion {
            text: full.clone(),
            source: source.clone(),
            spans: spans.into(),
            translated: true,
            truncated: true,
        }))
    }
}

impl PageDisplayList {
    pub fn authored_paper(&self) -> Option<(Rect, f64)> {
        self.paper
    }

    pub fn overflow_translation_at(&self, x: f32, y: f32) -> Option<&str> {
        let point = Point::new(x.into(), y.into());
        self.text_regions.iter().rev().find_map(|r| match r {
            TextRegion::Fixed(f) if f.truncated && f.spans.iter().any(|s| s.contains(point)) => {
                Some(f.text.as_ref())
            }
            _ => None,
        })
    }
    pub(super) fn hit_fixed(&self, x: f32, y: f32, exact: bool) -> Option<PageTextHit> {
        let point = Point::new(x.into(), y.into());
        let mut distance = f64::INFINITY;
        let mut nearest = None;
        for (index, region) in self.text_regions.iter().enumerate().rev() {
            let TextRegion::Fixed(f) = region else {
                continue;
            };
            for span in f.spans.iter() {
                if span.contains(point) {
                    let hit = f.hit_test(x, y, true)?;
                    return Some(PageTextHit {
                        region_index: index,
                        byte_index: hit.byte_index,
                        cluster_start: hit.cluster_start,
                        cluster_end: hit.cluster_end,
                    });
                }
                if !exact {
                    let d = rect_distance_squared(span.rect, point);
                    if d < distance {
                        distance = d;
                        nearest = Some((index, f));
                    }
                }
            }
        }
        let (index, region) = nearest?;
        let hit = region.hit_test(x, y, false)?;
        Some(PageTextHit {
            region_index: index,
            byte_index: hit.byte_index,
            cluster_start: hit.cluster_start,
            cluster_end: hit.cluster_end,
        })
    }
    pub(super) fn fixed_highlight(&self, ranges: &[SourceRange], clip: Option<Rect>) -> BezPath {
        let mut path = BezPath::new();
        for region in &self.text_regions {
            let TextRegion::Fixed(f) = region else {
                continue;
            };
            for bytes in ranges.iter().filter_map(|r| f.byte_range_for_source(r)) {
                for span in f
                    .spans
                    .iter()
                    .filter(|s| s.byte_range.start < bytes.end && s.byte_range.end > bytes.start)
                {
                    let poly = if let Some(shape) = &span.shape {
                        if let Some(c) = clip {
                            clip_polygon(shape.to_vec(), Affine::IDENTITY, c)
                        } else {
                            shape.to_vec()
                        }
                    } else {
                        let r = clip.map_or(span.rect, |c| c.intersect(span.rect));
                        if r.is_zero_area() {
                            continue;
                        }
                        corners(r).to_vec()
                    };
                    if poly.len() >= 3 {
                        path.move_to(poly[0]);
                        for p in &poly[1..] {
                            path.line_to(*p)
                        }
                        path.close_path();
                    }
                }
            }
        }
        path
    }
}
