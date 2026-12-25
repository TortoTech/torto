//! Join the final pagination geometry back to the sparse set of authored
//! boxes. No synthetic blocks are added to the selectable reading flow.
use super::*;
use rebook_publication::{AuthoredBox, BackgroundLayer};
use std::collections::HashMap;

pub struct DecorationFragment {
    pub style: Arc<AuthoredBox>,
    pub rect: FixedPageTextRect,
    pub layers: Vec<(BackgroundLayer, RasterImage)>,
    pub before: f32,
    pub total: f32,
    pub cell: bool,
}

pub(super) fn insets(style: &BlockStyle) -> [f32; 4] {
    let mut edges = [0.; 4];
    let mut cursor = style.decoration.as_deref();
    while let Some(d) = cursor {
        if !d.canvas {
            for (i, edge) in edges.iter_mut().enumerate() {
                *edge += d.borders.map_or(0., |b| b[i].width);
                // Inline-start padding has already been folded into margin_start.
                if i != 3 {
                    *edge += d.padding[i];
                }
            }
        }
        cursor = d.parent.as_deref();
    }
    edges
}
type Key<'a> = (&'a str, &'a str);
fn key(s: &SourceRange) -> Key<'_> {
    (s.start.spine.as_str(), &s.start.node)
}
fn collect<'a>(blocks: &'a [&Block]) -> HashMap<Key<'a>, &'a Arc<AuthoredBox>> {
    let mut styles = HashMap::new();
    for b in blocks {
        if let Block::Text(t) = b {
            if let (Some(s), Some(d)) = (&t.source, &t.style.decoration) {
                styles.insert(key(s), d);
            }
            continue;
        }
        for t in b.text_blocks() {
            if let (Some(s), Some(d)) = (&t.source, &t.style.decoration) {
                styles.insert(key(s), d);
            }
        }
        let images = match b {
            Block::Image(i) => std::slice::from_ref(i),
            Block::Figure(f) => f.images.as_slice(),
            _ => continue,
        };
        for i in images {
            if let (Some(s), Some(d)) = (&i.source, &i.decoration) {
                styles.insert(key(s), d);
            }
        }
    }
    styles
}
impl LayoutEngine {
    pub(super) fn decorate(
        &self,
        source: &dyn BookSource,
        blocks: &[&Block],
        geom: PageGeometry,
        pages: &mut [PageLayout],
    ) {
        let styles = collect(blocks);
        if styles.is_empty()
            && !blocks
                .iter()
                .any(|b| matches!(b,Block::Separator(s) if s.style.decoration.is_some()))
        {
            return;
        }
        let mut cached = HashMap::new();
        let mut spans: HashMap<u32, Vec<(usize, usize)>> = HashMap::new();
        for (page_no, page) in pages.iter_mut().enumerate() {
            let mut groups: HashMap<u32, usize> = HashMap::new();
            let mut put = |d: &Arc<AuthoredBox>, rect: FixedPageTextRect, cell: bool| {
                let mut stack = vec![d];
                while let Some(parent) = stack.last().and_then(|x| x.parent.as_ref()) {
                    stack.push(parent)
                }
                for style in stack.into_iter().rev() {
                    let canvas = style.canvas;
                    let mut r = rect;
                    if canvas {
                        r = FixedPageTextRect {
                            x: geom.left,
                            y: 0.,
                            width: geom.width,
                            height: page.viewport.height as f32,
                        };
                    }
                    if !cell && let Some(&idx) = groups.get(&style.group) {
                        let f = &mut page.decorations[idx];
                        let bottom = (f.rect.y + f.rect.height).max(r.y + r.height);
                        let right = (f.rect.x + f.rect.width).max(r.x + r.width);
                        f.rect.y = f.rect.y.min(r.y);
                        f.rect.x = f.rect.x.min(r.x);
                        f.rect.height = bottom - f.rect.y;
                        f.rect.width = right - f.rect.x;
                        continue;
                    }
                    let layers = style
                        .layers
                        .iter()
                        .filter_map(|layer| {
                            let raster = cached
                                .entry(layer.href.clone())
                                .or_insert_with(|| {
                                    let block = ImageBlock {
                                        decoration: None,
                                        href: layer.href.clone(),
                                        alt: String::new(),
                                        style: Default::default(),
                                        source: None,
                                        formula: None,
                                        formula_image: false,
                                        ocr_text: None,
                                        text_layer: None,
                                    };
                                    self.load_raster(source, &block).ok()
                                })
                                .as_ref()?
                                .clone();
                            Some((layer.clone(), raster))
                        })
                        .collect();
                    let index = page.decorations.len();
                    if !cell {
                        groups.insert(style.group, index);
                        if !canvas && !style.clone_edges {
                            spans.entry(style.group).or_default().push((page_no, index))
                        }
                    }
                    page.decorations.push(DecorationFragment {
                        style: Arc::clone(style),
                        rect: r,
                        layers,
                        before: 0.,
                        total: r.height,
                        cell,
                    });
                }
            };
            for item in &page.items {
                match item {
                    PageItem::Text(t) => {
                        let Some(d) = t.source.as_ref().and_then(|s| styles.get(&key(s))) else {
                            continue;
                        };
                        let Some(first) = t.layout.get(t.lines.start) else {
                            continue;
                        };
                        let Some(last) = t.layout.get(t.lines.end.saturating_sub(1)) else {
                            continue;
                        };
                        let top = first.metrics().block_min_coord + t.origin_y;
                        let bottom = last.metrics().block_max_coord + t.origin_y;
                        let pad = |i: usize| d.padding[i] + d.borders.map_or(0., |b| b[i].width);
                        let y = (top - pad(0)).max(geom.top);
                        put(
                            d,
                            FixedPageTextRect {
                                x: geom.left,
                                y,
                                width: geom.width,
                                height: (bottom + pad(2)).min(geom.bottom) - y,
                            },
                            false,
                        );
                    }
                    PageItem::Image(i) => {
                        if let Some(d) = i.source.as_ref().and_then(|s| styles.get(&key(s))) {
                            put(d, i.visible_rect(), false);
                        }
                    }
                    PageItem::Table(table) => {
                        for c in &table.cells {
                            if let Some(d) = c
                                .text
                                .as_ref()
                                .and_then(|t| t.source.as_ref())
                                .and_then(|s| styles.get(&key(s)))
                            {
                                put(
                                    d,
                                    FixedPageTextRect {
                                        x: c.x,
                                        y: c.y,
                                        width: c.width,
                                        height: c.height,
                                    },
                                    true,
                                )
                            }
                        }
                    }
                    PageItem::Fixed(_) => {}
                    PageItem::Separator(s) => {
                        if let Some(d) = &s.decoration {
                            put(
                                d,
                                FixedPageTextRect {
                                    x: s.x,
                                    y: s.y,
                                    width: s.width,
                                    height: s.height,
                                },
                                false,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        for span in spans.values().filter(|s| s.len() > 1) {
            let total = span
                .iter()
                .map(|&(p, i)| pages[p].decorations[i].rect.height)
                .sum();
            let mut before = 0.;
            for &(p, i) in span {
                let f = &mut pages[p].decorations[i];
                f.total = total;
                f.before = before;
                before += f.rect.height;
            }
        }
    }
}
