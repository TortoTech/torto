//! Shared fitting policy for original PDF overlays and authored XHTML frames.
use super::*;
use unicode_segmentation::UnicodeSegmentation;

/// The shaper reports the smaller width/height fit ratio. Only overflow at
/// the minimum size incurs a prefix search. Always shape the ellipsis too.
pub(crate) fn fit_text<T>(
    text: &str,
    initial: f32,
    floor: f32,
    mut shape: impl FnMut(&str, f32) -> (T, f32),
) -> (T, bool) {
    let mut size = initial.max(floor);
    loop {
        let (result, ratio) = shape(text, size);
        if ratio >= 0.9999 {
            return (result, false);
        }
        if size <= floor {
            break;
        }
        size = (size * ratio).min(size * 0.965).max(floor);
    }
    let (mut best, ratio) = shape("…", floor);
    if ratio < 1. {
        // Very small page numbers and labels can be shorter than one line.
        return (shape("…", floor * ratio.max(0.01)).0, true);
    }
    let ends: Vec<_> = text.grapheme_indices(true).map(|(i, _)| i).collect();
    let (mut lo, mut hi) = (1, ends.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (result, ratio) = shape(&format!("{}…", text[..ends[mid]].trim_end()), floor);
        if ratio >= 0.9999 {
            best = result;
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (best, true)
}

impl Painter<'_> {
    pub(super) fn replace_translations(&mut self) {
        if self.faces.is_empty() {
            return;
        }
        // Gather glyph boxes in the first run's local coordinates. Multiple
        // paragraphs can share the same oversized, transformed parent.
        let mut groups: HashMap<usize, (usize, Affine, Rect, Rgba)> = HashMap::new();
        for (index, d) in self.draws.iter().enumerate() {
            let Some(pos) = d.offset else { continue };
            if !self.faces.contains_key(&pos.paragraph) {
                continue;
            }
            let Paint::Text(layout, color) = &d.paint else {
                continue;
            };
            let rect = Rect::new(0., 0., layout.full_width() as f64, layout.height() as f64);
            groups
                .entry(pos.paragraph)
                .and_modify(|(_, m, r, _)| {
                    *r = r.union((m.inverse() * d.transform).transform_rect_bbox(rect));
                })
                .or_insert((index, d.transform, rect, *color));
        }
        let mut skip = vec![false; self.draws.len()];
        for (idx, draw) in self.draws.iter().enumerate() {
            if let Some(offset) = draw.offset
                && let Some((first, _, r, _)) = groups.get(&offset.paragraph)
            {
                skip[idx] = *first != idx && !r.is_zero_area();
            }
        }
        for (id, (idx, world, rect, color)) in groups {
            if rect.is_zero_area() {
                continue;
            }
            let face = self.faces.remove(&id).unwrap();
            let mut draw = self.translation_draw(id, face, color, world, rect, "");
            draw.clips = std::mem::take(&mut self.draws[idx].clips);
            draw.clips.push((world, rect));
            self.draws[idx] = draw;
        }
        let mut flags = skip.into_iter();
        self.draws.retain(|_| !flags.next().unwrap());
    }

    pub(super) fn translation_draw(
        &mut self,
        id: usize,
        mut face: FixedFont,
        color: Rgba,
        world: Affine,
        rect: Rect,
        prefix: &str,
    ) -> Draw {
        let text = self.paragraphs[id].translation.clone().unwrap();
        face.nowrap = false;
        face.tracking = 0.;
        face.line_height = face.line_height.clamp(1., 1.25);
        let size = face.size;
        let (layout, truncated) = fit_text(&text, size, size * 0.8, |s, font_size| {
            face.size = font_size;
            let display = if prefix.is_empty() {
                Cow::Borrowed(s)
            } else {
                Cow::Owned(format!("{prefix}{s}"))
            };
            let layout = self.text(&face, color, &display, rect.width());
            let ratio = (rect.width() as f32 / layout.full_width().max(0.01))
                .min(rect.height() as f32 / layout.height().max(0.01));
            (layout, ratio)
        });
        Draw {
            clips: vec![],
            transform: world * Affine::translate((rect.x0, rect.y0)),
            paint: Paint::Text(layout, color),
            truncated,
            offset: Some(FixedOffset {
                uppercase: false,
                paragraph: id,
                byte: 0,
                len: text.len(),
            }),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_preserves_graphemes_and_never_inverts_size_bounds() {
        let shape = |s: &str, n: f32| {
            (
                (s.to_owned(), n),
                16. / (s.graphemes(true).count() as f32 * n),
            )
        };
        assert_eq!(fit_text("ab", 10., 5., shape), (("ab".into(), 8.), false));
        assert_eq!(
            fit_text("a👩‍🚀xyz", 5.2, 5., shape),
            (("a👩‍🚀…".into(), 5.), true)
        );
    }
}
