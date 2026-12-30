//! A formatting context in the authored coordinate system. The paginator
//! measures local content only. It never creates spine pages or applies zoom.
use super::*;

#[derive(Clone, Copy)]
pub(crate) struct FlowBox {
    pub width: f32,
    pub raster_height: u32,
    pub nowrap: bool,
}

impl Painter<'_> {
    pub(super) fn flow(
        &mut self,
        node: &FixedNode,
        width: f64,
        height: f64,
    ) -> Option<(Box<PageLayout>, f64)> {
        if node.flow.is_empty() || width <= 0. || !width.is_finite() || node.font.size <= 0. {
            return None;
        }
        // Extra height is measurement space, not a bitmap. A pathological
        // overflow falls back to the canvas path instead of losing later pages.
        let viewport = LayoutViewport::new(width.ceil() as u32, 65536)
            .ok()?
            .with_raster_scale(self.dpi as f32);
        let mut style = ReaderStyle {
            spread: SpreadMode::Single,
            horizontal_margin: 0.,
            top_margin: 0.,
            bottom_margin: 0.,
            foreground: node.color,
            writing_system: self.source.book().metadata.writing_system(),
            ..Default::default()
        };
        style.typesetting.mode = TypesettingMode::Book;
        style.typography.minimum_font_size = 1.;
        style.typography.font_size = 16.;
        let family = self.family(&node.font);
        style.typography.default_font = ReaderDefaultFont::Other;
        style.typography.other_font = family.clone();
        style.typography.default_cjk_font = family;
        style.typography.font_weight = node.font.weight;
        let target = self.engine.raster_target;
        let previous = self.engine.fixed_box.replace(FlowBox {
            width: width as f32,
            raster_height: height.ceil() as u32,
            nowrap: node.font.nowrap,
        });
        let result = self
            .engine
            .layout_fragments(self.source, &[&node.flow], viewport, &style);
        self.engine.fixed_box = previous;
        self.engine.raster_target = target;
        let mut pages = result.ok()?.pages;
        if pages.len() != 1 {
            return None;
        }
        let page = pages.pop()?;
        let height = page
            .items
            .iter()
            .filter_map(PageItem::content_bottom)
            .reduce(f32::max)?;
        Some((Box::new(page), height.into()))
    }

    // Measure first. A replacement can then be fitted to its original
    // paragraph or cell without resizing the table or moving adjacent boxes.
    pub(super) fn draw_flow(&mut self, node: &FixedNode, world: Affine, mut page: Box<PageLayout>) {
        let mut replacements = Vec::new();
        if !self.translations.is_empty() {
            let mut replace = |text: &TextPlacement| -> Option<()> {
                let id = *self.translations.get(&text.source.as_ref()?.start.node)?;
                let first = text.layout.get(text.lines.start)?;
                let last = text.layout.get(text.lines.end.checked_sub(1)?)?;
                let left = text.origin_x + first.metrics().inline_min_coord;
                let rect = Rect::new(
                    left.into(),
                    (text.origin_y + first.metrics().block_min_coord).into(),
                    (text.origin_x + text.available_width).into(),
                    (text.origin_y + last.metrics().block_max_coord).into(),
                );
                if rect.is_zero_area() || !text.inline_images.is_empty() {
                    return None;
                }
                let mut face = node.font.clone();
                if let Some(run) = first.body_runs().next() {
                    face.size = run.font_size();
                }
                replacements.push((
                    id,
                    face,
                    rect,
                    text.text[..text.source_text_start].to_owned(),
                ));
                Some(())
            };
            page.items.retain_mut(|item| match item {
                PageItem::Text(text) => replace(text).is_none(),
                PageItem::Table(table) => {
                    for cell in &mut table.cells {
                        if cell.text.as_ref().and_then(&mut replace).is_some() {
                            cell.text = None;
                        }
                    }
                    true
                }
                _ => true,
            });
        }
        self.draw(world, Paint::Flow(page));
        for (id, face, rect, prefix) in replacements {
            let mut draw = self.translation_draw(id, face, node.color, world, rect, &prefix);
            draw.clips.extend_from_slice(&self.clips);
            draw.clips.push((world, rect));
            self.draws.push(draw);
        }
    }

    pub(super) fn decoration(
        &mut self,
        node: &FixedNode,
        world: Affine,
        outer: Rect,
        padding: [f64; 4],
    ) {
        let Some(style) = &node.decoration else {
            return;
        };
        if outer.is_zero_area() {
            return;
        }
        let mut style = (**style).clone();
        style.padding = padding.map(|x| x as f32);
        if let Some(sides) = &mut style.borders {
            for side in sides {
                side.color.get_or_insert(node.color);
            }
        }
        let layers = style
            .layers
            .iter()
            .filter_map(|layer| {
                let image = self.load_image(&layer.href, world, outer)?;
                Some((layer.clone(), image))
            })
            .collect();
        let rect = FixedPageTextRect {
            x: 0.,
            y: 0.,
            width: outer.width() as f32,
            height: outer.height() as f32,
        };
        self.draw(
            world,
            Paint::Decoration(Box::new(DecorationFragment {
                style: Arc::new(style),
                rect,
                layers,
                before: 0.,
                total: rect.height,
                cell: false,
            })),
        );
    }
}
