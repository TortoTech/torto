//! Replay the same display lists and interaction layers into the CPU painter.
//! Only the visible viewport is recorded, never a second copy of the GPU cache.
use anyrender::{PaintScene, Scene};
use kurbo::{Affine, Rect};
use peniko::Fill;

use crate::reader::DesktopReader;

impl DesktopReader {
    pub(crate) fn cpu_page_scene(&mut self, scale: f32) -> Scene {
        let mut scene = Scene::new();
        let view = self.pdf_view_affine();
        let to_device = Affine::scale(f64::from(scale)) * view;
        let transform = if self.is_scroll_mode() {
            self.cpu_scroll(&mut scene, to_device)
        } else {
            self.cpu_spread(&mut scene, to_device);
            Affine::IDENTITY
        };
        let transform = view * transform;
        if transform == Affine::IDENTITY {
            return scene;
        }
        let mut positioned = Scene::new();
        positioned.append_scene(scene, transform);
        positioned
    }

    fn cpu_spread(&mut self, scene: &mut Scene, to_device: Affine) {
        let positions = self.reader.current_spread_positions().unwrap_or_default();
        let spread = match self.reader.current_spread() {
            Ok(spread) => spread,
            Err(error) => {
                self.error = Some(format!("组合双页失败：{error}"));
                return;
            }
        };
        spread.primary.paint_background(scene);
        let pages = std::iter::once((&spread.primary, spread.primary_offset_x)).chain(
            spread
                .secondary
                .as_ref()
                .map(|page| (page, spread.secondary_offset_x)),
        );
        for (index, (page, x)) in pages.clone().enumerate() {
            let patch = positions
                .get(index)
                .and_then(|p| self.pdf_zoom.patch(p.section_index))
                .filter(|_| self.pdf_zoom_enabled());
            page.paint_image_layer_for_device(scene, x, None, patch, None, to_device);
            self.paint_page_overlays(page, scene, x);
        }
        for (page, x) in pages {
            page.paint_non_image_content_at(scene, x);
            self.paint_page_foreground(page, scene, x);
        }
    }

    fn cpu_scroll(&mut self, scene: &mut Scene, to_device: Affine) -> Affine {
        let Some(viewport) = self.scroll_viewport else {
            return Affine::IDENTITY;
        };
        let layout = match self.current_scroll_layout() {
            Ok(layout) => layout,
            Err(error) => {
                self.error = Some(format!("生成滑动章节失败：{error}"));
                return Affine::IDENTITY;
            }
        };
        let padding = self.scroll_content_padding(viewport.size.y);
        let bottom = viewport.offset_y + viewport.size.y;
        let preview = Affine::translate((f64::from(self.preview_offset_x(viewport.size.x)), 0.));
        let to_device = to_device * preview;
        self.paint_scroll_backdrop(scene, viewport, padding);
        let mut text = Scene::new();
        let mut foreground = Scene::new();
        let focus = self
            .is_focus_mode()
            .then(|| self.focus_units.get(self.focus_unit_index))
            .flatten()
            .map(|unit| unit.paint_ranges.as_slice());
        for (index, entry) in layout.pages.iter().enumerate() {
            let top = layout.page_tops[index] + padding;
            let height = layout.page_heights[index];
            if top + height <= viewport.offset_y || top >= bottom {
                continue;
            }
            let page = &entry.page;
            let origin = layout.page_origins[index];
            let y = top - viewport.offset_y - origin;
            let offset = Affine::translate((0., f64::from(y)));
            let clip = Rect::new(
                0.,
                f64::from(origin),
                f64::from(page.width()),
                f64::from(origin + height),
            );
            let visible = clip.intersect(Rect::new(
                0.,
                f64::from(-y),
                clip.x1,
                f64::from(viewport.size.y - y),
            ));
            let mut layer = Scene::new();
            layer.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
            let patch = self
                .pdf_zoom
                .patch(entry.position.section_index)
                .filter(|_| self.pdf_zoom_enabled());
            page.paint_image_layer_for_device(
                &mut layer, 0., Some(visible), patch, focus, to_device * offset,
            );
            layer.pop_layer();
            scene.append_scene(layer, offset);

            let mut layer = Scene::new();
            layer.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
            page.paint_non_image_content_at(&mut layer, 0.);
            layer.pop_layer();
            text.append_scene(layer, offset);

            let mut layer = Scene::new();
            let border = Rect::new(clip.x0, clip.y0 - 4., clip.x1, clip.y1 + 4.);
            layer.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &border);
            self.paint_page_foreground(page, &mut layer, 0.);
            layer.pop_layer();
            foreground.append_scene(layer, offset);
        }
        self.paint_scroll_overlays(scene, &layout, viewport, padding);
        scene.append_scene(text, Affine::IDENTITY);
        scene.append_scene(foreground, Affine::IDENTITY);
        self.paint_scroll_bridges(scene, &layout, viewport, padding);
        self.paint_focus_surroundings(scene, viewport, padding);
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::ScrollViewportState;
    use anyrender::ImageRenderer;
    use anyrender_vello_cpu::VelloCpuImageRenderer;
    use rebook_layout::SpreadMode;

    #[test]
    fn software_reader_draws_ink_in_spreads_and_scrolled_focus_without_gpu_cache() {
        for spread in [SpreadMode::Single, SpreadMode::Double, SpreadMode::Scroll] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            let mut style = reader.reader.style();
            style.spread = spread;
            reader.reader.set_style(style).unwrap();
            reader.invalidate_page_scenes();
            if spread == SpreadMode::Scroll {
                let layout = reader.current_scroll_layout().unwrap();
                reader.rebuild_focus_units(&layout);
                reader.scroll_viewport = Some(ScrollViewportState {
                    size: egui::vec2(800., 600.),
                    offset_y: reader.scroll_content_padding(600.),
                });
            }
            let scene = reader.cpu_page_scene(1.25);
            let mut renderer = VelloCpuImageRenderer::new(1000, 750);
            let mut pixels = Vec::new();
            renderer.render_to_vec(
                |p| {
                    p.fill(
                        Fill::NonZero,
                        Affine::IDENTITY,
                        peniko::Color::WHITE,
                        None,
                        &Rect::new(0., 0., 1000., 750.),
                    );
                    p.append_scene(scene, Affine::scale(1.25));
                },
                &mut pixels,
            );
            let paper = &pixels[..4];
            let ink = pixels
                .chunks_exact(4)
                .filter(|px| px[0].abs_diff(paper[0]) > 40)
                .count();
            assert!(ink > 100, "missing ink for {spread:?}: {ink}");
            assert_eq!(reader.page_scene_cache_bytes(), 0);
        }
    }
}
