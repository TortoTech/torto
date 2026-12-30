//! Compile CSS boxes once, using page-local coordinates. Background images
//! participate in the deferred raster path but never in image hit testing.
use super::*;
use rebook_layout::DecorationFragment;
use rebook_publication::{BackgroundSize, Border, BoxEdge, LineStyle};
use std::collections::{BTreeMap, HashMap};

type CellKey = (u32, u32);
type Sides = [Border; 4];
pub(super) type Cells = HashMap<CellKey, (bool, Option<Sides>, bool)>;
fn key(x: f32, y: f32) -> CellKey {
    (x.to_bits(), y.to_bits())
}
fn rect(f: &DecorationFragment) -> Rect {
    let r = f.rect;
    Rect::new(
        r.x.into(),
        r.y.into(),
        (r.x + r.width).into(),
        (r.y + r.height).into(),
    )
}
fn fill(out: &mut Vec<DisplayCommand>, r: Rect, c: Rgba) {
    if c.alpha > 0 && r.width() > 0. && r.height() > 0. {
        out.push(DisplayCommand::FillRect(FillRectCommand {
            rect: r,
            color: color(c),
        }))
    }
}
fn inset(r: Rect, f: &DecorationFragment, edge: BoxEdge) -> Rect {
    let mut sides = [0.; 4];
    if edge != BoxEdge::Border {
        for (i, x) in sides.iter_mut().enumerate() {
            *x = f.style.borders.map_or(0., |b| b[i].width) as f64;
            if edge == BoxEdge::Content {
                *x += f.style.padding[i] as f64
            }
        }
    }
    Rect::new(
        r.x0 + sides[3],
        r.y0 + sides[0],
        r.x1 - sides[1],
        r.y1 - sides[2],
    )
}
fn background(out: &mut Vec<DisplayCommand>, f: &DecorationFragment, budget: &mut usize) {
    let area = rect(f);
    let full = Rect::new(
        area.x0,
        area.y0 - f.before as f64,
        area.x1,
        area.y0 + f64::from(f.total - f.before),
    );
    if let Some(c) = f.style.fill {
        fill(
            out,
            area.intersect(inset(
                full,
                f,
                f.layers.last().map_or(BoxEdge::Border, |(l, _)| l.clip),
            )),
            c,
        )
    }
    for (layer, img) in f.layers.iter().rev() {
        let origin = inset(full, f, layer.origin);
        let clip = inset(full, f, layer.clip).intersect(area);
        if origin.width() <= 0.
            || origin.height() <= 0.
            || clip.width() <= 0.
            || clip.height() <= 0.
        {
            continue;
        }
        let (iw, ih) = (img.width as f64, img.height as f64);
        if iw == 0. || ih == 0. {
            continue;
        }
        let sx = origin.width() / iw;
        let sy = origin.height() / ih;
        let (w, h) = match layer.size {
            BackgroundSize::Contain => (iw * sx.min(sy), ih * sx.min(sy)),
            BackgroundSize::Cover => (iw * sx.max(sy), ih * sx.max(sy)),
            BackgroundSize::Explicit([a, b]) => match (
                a.map(|v| v.resolve(origin.width() as f32) as f64),
                b.map(|v| v.resolve(origin.height() as f32) as f64),
            ) {
                (None, None) => (iw, ih),
                (Some(w), None) => (w, w * ih / iw),
                (None, Some(h)) => (h * iw / ih, h),
                (Some(w), Some(h)) => (w, h),
            },
        };
        if w < 0.25 || h < 0.25 || !w.is_finite() || !h.is_finite() {
            continue;
        }
        let axis = |i: usize, start: f64, size: f64, tile: f64, lo: f64, hi: f64| {
            let mut pos = start + layer.position[i].resolve((size - tile) as f32) as f64;
            if !layer.repeat[i] {
                return (pos, 1usize);
            }
            pos = lo - (lo - pos).rem_euclid(tile);
            (pos, ((hi - pos) / tile).ceil() as usize)
        };
        let (x, nx) = axis(0, origin.x0, origin.width(), w, clip.x0, clip.x1);
        let (y, ny) = axis(1, origin.y0, origin.height(), h, clip.y0, clip.y1);
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        let data = ImageData {
            data: img
                .blob
                .clone()
                .unwrap_or_else(|| Blob::new(Arc::new(img.pixels.clone()))),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: img.width,
            height: img.height,
        };
        let grayscale = Arc::new(std::sync::OnceLock::new());
        for i in 0..ny {
            for j in 0..nx {
                if *budget == 0 {
                    return;
                }
                *budget -= 1;
                let x = x + j as f64 * w;
                let y = y + i as f64 * h;
                let bounds = Rect::new(x, y, x + w, y + h).intersect(clip);
                if bounds.width() <= 0. || bounds.height() <= 0. {
                    continue;
                }
                out.push(DisplayCommand::Image(ImageCommand {
                    clip: Some(bounds),
                    origin: img.origin.clone(),
                    formula: None,
                    image: ImageBrush::new(data.clone()),
                    grayscale: grayscale.clone(),
                    deferred: img.deferred.clone(),
                    transform: Affine::translate((x, y))
                        * Affine::scale_non_uniform(w / iw, h / ih),
                    bounds,
                    width: img.width,
                    height: img.height,
                    pixels: img.pixels.clone(),
                    interactive: false,
                    source: None,
                }))
            }
        }
    }
}

fn draw(
    out: &mut Vec<DisplayCommand>,
    horizontal: bool,
    at: f64,
    lo: f64,
    hi: f64,
    b: Border,
    default: Color,
) {
    if b.width <= 0. || matches!(b.style, LineStyle::Hidden | LineStyle::None) || hi <= lo {
        return;
    }
    let width = b.width as f64;
    let mut rule = |pos: f64, start: f64, end: f64, width: f64| {
        // The stroke backend uses round caps. Keep dotted gaps open and
        // prevent square CSS corners from protruding beyond the border box.
        if b.style == LineStyle::Dashed {
            let half = width * 0.5;
            let rect = if horizontal {
                Rect::new(start, pos - half, end, pos + half)
            } else {
                Rect::new(pos - half, start, pos + half, end)
            };
            out.push(DisplayCommand::FillRect(FillRectCommand {
                rect,
                color: b.color.map_or(default, color),
            }));
            return;
        }
        let xy = |x| if horizontal { (x, pos) } else { (pos, x) };
        out.push(DisplayCommand::Rule(RuleCommand {
            start: xy(start),
            end: xy(end),
            width,
            color: b.color.map_or(default, color),
        }))
    };
    match b.style {
        LineStyle::Double if width >= 2. => {
            rule(at - width / 3., lo, hi, width / 3.);
            rule(at + width / 3., lo, hi, width / 3.)
        }
        LineStyle::Dotted | LineStyle::Dashed => {
            let unit = if b.style == LineStyle::Dotted {
                width
            } else {
                3. * width
            }
            .max(0.75);
            let count = ((hi - lo) / (unit * 2.)).ceil() as usize;
            for i in 0..count.min(512) {
                let start = lo + i as f64 * 2. * unit;
                if b.style == LineStyle::Dotted {
                    let center = start + 0.5 * width;
                    if center <= hi {
                        rule(at, center, center + 0.01, width);
                    }
                } else {
                    rule(at, start, hi.min(start + unit), width);
                }
            }
        }
        _ => rule(
            at,
            lo + 0.5 * width,
            (hi - 0.5 * width).max(lo + 0.5 * width),
            width,
        ),
    }
}
fn edges(r: Rect, sides: Sides, inside: bool, mut accept: impl FnMut(bool, f64, f64, f64, Border)) {
    for (i, b) in sides.into_iter().enumerate() {
        let horizontal = i % 2 == 0;
        let at = [r.y0, r.x1, r.y1, r.x0][i];
        let delta = if inside {
            b.width as f64 * 0.5 * if i == 0 || i == 3 { 1. } else { -1. }
        } else {
            0.
        };
        let (lo, hi) = if horizontal {
            (r.x0, r.x1)
        } else {
            (r.y0, r.y1)
        };
        accept(horizontal, at + delta, lo, hi, b);
    }
}

pub(super) fn fragments(
    out: &mut Vec<DisplayCommand>, fragments: &[DecorationFragment], budget: &mut usize,
) -> Cells {
    let mut cells = Cells::new();
    for f in fragments {
        background(out, f, budget);
        if f.cell {
            cells.insert(
                key(f.rect.x, f.rect.y),
                (
                    f.style.fill.is_some() || !f.layers.is_empty(),
                    f.style.borders,
                    f.style.collapse,
                ),
            );
        } else if let Some(mut sides) = f.style.borders {
            if f.before > 0. {
                sides[0] = Border::default()
            }
            if f.before + f.rect.height + 0.01 < f.total {
                sides[2] = Border::default()
            }
            edges(rect(f), sides, true, |h, at, lo, hi, b| {
                draw(out, h, at, lo, hi, b, Color::BLACK)
            });
        }
    }
    cells
}
pub(super) fn has_fill(cells: &Cells, c: &rebook_layout::TableCellPlacement) -> bool {
    cells.get(&key(c.x, c.y)).is_some_and(|x| x.0)
}

pub(super) fn table(out: &mut Vec<DisplayCommand>, table: &TablePlacement, cells: &Cells) {
    let mut grid = BTreeMap::new();
    let default = Border {
        color: Some(table.border),
        width: 1.,
        style: LineStyle::Solid,
    };
    for c in &table.cells {
        let r = Rect::new(
            c.x.into(),
            c.y.into(),
            (c.x + c.width).into(),
            (c.y + c.height).into(),
        );
        let style = cells.get(&key(c.x, c.y));
        let collapse = style.is_none_or(|s| s.2 || s.1.is_none());
        let sides = style.and_then(|s| s.1).unwrap_or([default; 4]);
        edges(r, sides, !collapse, |h, at, lo, hi, b| {
            if !collapse {
                draw(out, h, at, lo, hi, b, color(table.border));
                return;
            }
            let q = |x: f64| (x * 64.).round() as i32;
            let rank = |b: Border| {
                (
                    b.style == LineStyle::Hidden,
                    (b.width * 64.) as i32,
                    b.style as u8,
                )
            };
            let edge = grid.entry((h, q(at), q(lo), q(hi))).or_insert(b);
            if rank(b) > rank(*edge) {
                *edge = b
            }
        })
    }
    for ((h, at, lo, hi), b) in grid {
        draw(
            out,
            h,
            at as f64 / 64.,
            lo as f64 / 64.,
            hi as f64 / 64.,
            b,
            color(table.border),
        )
    }
}
pub(super) fn inline(
    out: &mut Vec<DisplayCommand>,
    r: Rect,
    paint: rebook_publication::InlinePaint,
    ink: Rgba,
) {
    if let Some(c) = paint.fill {
        fill(out, r, c)
    }
    if paint.sides != 0 {
        let sides = std::array::from_fn(|i| {
            if paint.sides & (1 << i) != 0 {
                paint.border
            } else {
                Border::default()
            }
        });
        edges(r, sides, true, |h, at, lo, hi, b| {
            draw(out, h, at, lo, hi, b, color(ink))
        });
    }
}
