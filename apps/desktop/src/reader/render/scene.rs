use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kurbo::{Affine, BezPath, Rect, RoundedRect, Shape};
use peniko::{Color, Fill, ImageData};
use rebook_formats::BookFormat;
use rebook_layout::quote_accent_color;
use rebook_reader::{ReaderPosition, ReaderSectionPage};
use rebook_renderer::PageDisplayList;
use vello::Scene;

use super::super::DesktopReader;
use super::vello::VelloScene;

static NEXT_LAYER_ID: AtomicU64 = AtomicU64::new(1);

const PAGE_SCENE_CACHE_CAPACITY: usize = 32;
const PDF_PAGE_SCENE_CACHE_CAPACITY: usize = 4;
const PAGE_SCENE_CACHE_BUDGET: usize = 32 * 1024 * 1024;
const ANNOTATION_MARK_COLOR: Color = Color::from_rgba8(
    rebook_renderer::ANNOTATION_HIGHLIGHT_COLOR[0],
    rebook_renderer::ANNOTATION_HIGHLIGHT_COLOR[1],
    rebook_renderer::ANNOTATION_HIGHLIGHT_COLOR[2],
    rebook_renderer::ANNOTATION_HIGHLIGHT_COLOR[3],
);
const TEXT_SELECTION_COLOR: Color = Color::from_rgba8(
    rebook_renderer::TEXT_SELECTION_COLOR[0],
    rebook_renderer::TEXT_SELECTION_COLOR[1],
    rebook_renderer::TEXT_SELECTION_COLOR[2],
    rebook_renderer::TEXT_SELECTION_COLOR[3],
);

fn focus_list_group_color() -> Color {
    if crate::ui::palette().dark {
        Color::from_rgba8(180, 180, 180, 24)
    } else {
        Color::from_rgba8(90, 90, 90, 20)
    }
}

fn focus_block_border_color() -> Color {
    let accent = crate::ui::palette().accent;
    Color::from_rgba8(accent.r(), accent.g(), accent.b(), accent.a())
}

fn focus_block_activation_color() -> Color {
    let accent = quote_accent_color(crate::ui::palette().dark);
    Color::from_rgba8(accent.red, accent.green, accent.blue, accent.alpha)
}

fn focus_unit_activation_color(structured: bool) -> Color {
    if structured {
        TEXT_SELECTION_COLOR
    } else {
        focus_block_activation_color()
    }
}

fn focus_footnote_icon_color() -> Color {
    let color = crate::ui::footnote_link_color();
    Color::from_rgba8(color.r(), color.g(), color.b(), color.a())
}

pub(in crate::reader) fn active_footnote_marker_color() -> egui::Color32 {
    crate::ui::footnote_link_color()
}

pub(in crate::reader) fn text_selection_fill() -> egui::Color32 {
    let rgba = TEXT_SELECTION_COLOR.to_rgba8();
    egui::Color32::from_rgba_unmultiplied(rgba.r, rgba.g, rgba.b, rgba.a)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PageSceneKey {
    section: usize,
    segment: usize,
    page: usize,
}

pub(crate) struct PageSceneLayers {
    pub(super) generation: u64,
    pub(super) underlay: Arc<Scene>,
    pub(super) content: Arc<Scene>,
    images: Arc<[ImageData]>,
}

pub(crate) struct ReaderScene {
    pub(crate) scene: Arc<Scene>,
    pub(crate) images: Arc<[ImageData]>,
    pub(crate) refresh_image_atlas: bool,
}

/// Retained scene streams excluding font files and image blobs shared with
/// the layout cache. Counts allocations, rather than just drawing commands.
pub(crate) fn scene_encoding_bytes(scene: &Scene) -> usize {
    fn bytes<T>(v: &Vec<T>) -> usize {
        v.capacity() * std::mem::size_of::<T>()
    }
    let e = scene.encoding();
    bytes(&e.path_tags)
        + bytes(&e.path_data)
        + bytes(&e.draw_tags)
        + bytes(&e.draw_data)
        + bytes(&e.transforms)
        + bytes(&e.styles)
        + bytes(&e.resources.patches)
        + bytes(&e.resources.color_stops)
        + bytes(&e.resources.glyphs)
        + bytes(&e.resources.glyph_runs)
        + bytes(&e.resources.normalized_coords)
}

const fn focus_unit_activation_visible(
    has_selection: bool,
    has_focus_selection_anchor: bool,
) -> bool {
    !(has_selection && has_focus_selection_anchor)
}

impl ReaderScene {
    fn new(scene: Scene, images: Arc<[ImageData]>) -> Self {
        // Vello's persistent image atlas must be refreshed whenever a rendered
        // scene references images. This is a scene-content invariant, not a
        // reading-mode behavior: classic and focus modes replay the same
        // ImageData through the same renderer.
        let refresh_image_atlas = !images.is_empty();
        Self {
            scene: Arc::new(scene),
            images,
            refresh_image_atlas,
        }
    }
}

fn evict_page_scene<T>(
    scenes: &mut HashMap<PageSceneKey, T>,
    lru: &mut VecDeque<PageSceneKey>,
    position: ReaderPosition,
) -> bool {
    let key = PageSceneKey {
        section: position.section_index,
        segment: position.segment_index,
        page: position.page_index,
    };
    lru.retain(|entry| *entry != key);
    scenes.remove(&key).is_some()
}

impl DesktopReader {
    pub(crate) fn page_scene(&mut self) -> ReaderScene {
        let mut result = self.untransformed_page_scene();
        let transform = self.pdf_view_affine();
        if transform != Affine::IDENTITY {
            let mut transformed = Scene::new();
            transformed.append(&result.scene, Some(transform));
            result.scene = Arc::new(transformed);
        }
        result
    }

    fn untransformed_page_scene(&mut self) -> ReaderScene {
        if self.is_scroll_mode() {
            return self.scroll_page_scene();
        }
        let layers = self.page_scene_layers();
        let mut scene = Scene::new();
        scene.append(&layers.underlay, None);
        let mut images = Vec::new();
        let positions = self.reader.current_spread_positions().unwrap_or_default();
        match self.reader.current_spread() {
            Ok(spread) => {
                let mut bridge = VelloScene::new(&mut scene);
                images.extend(spread.primary.paint_image_layer_with_patch(
                    &mut bridge,
                    spread.primary_offset_x,
                    None,
                    positions.first().and_then(|p|self.pdf_zoom.patch(p.section_index)).filter(|_|self.pdf_zoom_enabled()),
                ));
                self.paint_page_overlays(&spread.primary, &mut bridge, spread.primary_offset_x);
                if let Some(secondary) = spread.secondary {
                    images.extend(secondary.paint_image_layer_with_patch(
                        &mut bridge,
                        spread.secondary_offset_x,
                        None,
                        positions.get(1).and_then(|p|self.pdf_zoom.patch(p.section_index)).filter(|_|self.pdf_zoom_enabled()),
                    ));
                    self.paint_page_overlays(&secondary, &mut bridge, spread.secondary_offset_x);
                }
            }
            Err(error) => self.error = Some(format!("组合双页失败：{error}")),
        }
        scene.append(&layers.content, None);
        match self.reader.current_spread() {
            Ok(spread) => {
                let mut bridge = VelloScene::new(&mut scene);
                self.paint_page_foreground(&spread.primary, &mut bridge, spread.primary_offset_x);
                if let Some(secondary) = spread.secondary {
                    self.paint_page_foreground(&secondary, &mut bridge, spread.secondary_offset_x);
                }
            }
            Err(error) => self.error = Some(format!("组合双页失败：{error}")),
        }
        ReaderScene::new(scene, images.into())
    }

    fn scroll_page_scene(&mut self) -> ReaderScene {
        let Some(viewport) = self.scroll_viewport else {
            return ReaderScene::new(Scene::new(), Arc::from([]));
        };
        let layout = match self.current_scroll_layout() {
            Ok(layout) => layout,
            Err(error) => {
                self.error = Some(format!("生成滑动章节失败：{error}"));
                return ReaderScene::new(Scene::new(), Arc::from([]));
            }
        };
        let content_padding = self.scroll_content_padding(viewport.size.y);
        let visible_bottom = viewport.offset_y + viewport.size.y;
        let mut scene = Scene::new();
        self.paint_scroll_backdrop(&mut scene, viewport, content_padding);
        let mut images = Vec::new();
        let mut text = Scene::new();
        let mut foreground = Scene::new();
        for (index, entry) in layout.pages.iter().enumerate() {
            let top = layout.page_tops[index] + content_padding;
            let bottom = top + layout.page_heights[index];
            if bottom <= viewport.offset_y || top >= visible_bottom {
                continue;
            }
            let layers = self.scroll_page_layers(entry);
            let mut page_scene = Scene::new();
            let clip = Rect::new(
                0.0,
                f64::from(layout.page_origins[index]),
                f64::from(entry.page.width()),
                f64::from(layout.page_origins[index] + layout.page_heights[index]),
            );
            page_scene.push_clip_layer(peniko::Fill::NonZero, Affine::IDENTITY, &clip);
            page_scene.append(&layers.underlay, None);
            let origin = layout.page_origins[index];
            let visible_clip = clip.intersect(Rect::new(
                clip.x0,
                f64::from(viewport.offset_y - top + origin),
                clip.x1,
                f64::from(visible_bottom - top + origin),
            ));
            let focus_ranges = self
                .is_focus_mode()
                .then(|| self.focus_units.get(self.focus_unit_index))
                .flatten()
                .map(|unit| unit.paint_ranges.as_slice());
            images.extend(entry.page.paint_image_layer_with_focus(
                &mut VelloScene::new(&mut page_scene),
                0.0,
                Some(visible_clip),
                self.pdf_zoom.patch(entry.position.section_index).filter(|_|self.pdf_zoom_enabled()),
                focus_ranges,
            ));
            page_scene.pop_layer();
            let transform = Affine::translate((
                0.0,
                f64::from(top - viewport.offset_y - layout.page_origins[index]),
            ));
            scene.append(&page_scene, Some(transform));
            let mut page_text = Scene::new();
            page_text.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &clip);
            page_text.append(&layers.content, None);
            page_text.pop_layer();
            text.append(&page_text, Some(transform));
            // Borders and reference bars can extend into inter-paragraph space.
            // Keep the text clip intact while preserving foreground indicators.
            let border_clip = Rect::new(clip.x0, clip.y0 - 4.0, clip.x1, clip.y1 + 4.0);
            let mut page_foreground = Scene::new();
            page_foreground.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &border_clip);
            self.paint_page_foreground(
                &entry.page,
                &mut VelloScene::new(&mut page_foreground),
                0.0,
            );
            page_foreground.pop_layer();
            foreground.append(&page_foreground, Some(transform));
        }
        self.paint_scroll_overlays(&mut scene, &layout, viewport, content_padding);
        scene.append(&text, None);
        scene.append(&foreground, None);
        self.paint_scroll_bridges(&mut scene, &layout, viewport, content_padding);
        self.paint_focus_surroundings(&mut scene, viewport, content_padding);
        let preview_x = f64::from(self.preview_offset_x(viewport.size.x));
        if preview_x != 0.0 {
            let mut positioned = Scene::new();
            positioned.append(&scene, Some(Affine::translate((preview_x, 0.0))));
            scene = positioned;
        }
        ReaderScene::new(scene, images.into())
    }

    pub(super) fn paint_scroll_overlays(
        &self,
        scene: &mut Scene,
        layout: &super::super::ScrollSectionLayout,
        viewport: super::super::ScrollViewportState,
        padding: f32,
    ) -> Rect {
        let mut bounds: Option<Rect> = None;
        // Compose one fill per mark in scroll coordinates. Per-page GPU clip
        // masks would cut off the AA overlap and expose a seam inside a paragraph.
        let mut paint = |ranges: &[rebook_publication::SourceRange],
                         color: Color,
                         exclude_tables: bool,
                         exclude_images: bool,
                         semantic_mark: bool| {
            let mut path = BezPath::new();
            for index in layout.geometry_pages(ranges) {
                let top = layout.page_tops[index] + padding;
                if top + layout.page_heights[index] <= viewport.offset_y
                    || top >= viewport.offset_y + viewport.size.y
                {
                    continue;
                }
                let page = &layout.pages[index].page;
                let mark_ranges;
                let ranges = if semantic_mark {
                    mark_ranges = page.source_mark_text_ranges(ranges);
                    mark_ranges.as_slice()
                } else { ranges };
                let selected;
                let ranges = if exclude_tables || exclude_images {
                    selected = ranges
                        .iter()
                        .filter(|range| {
                            (!exclude_tables
                                || page
                                    .source_table_bounds(std::slice::from_ref(*range))
                                    .is_empty())
                                && (!exclude_images
                                    || page
                                        .image_source_rects(std::slice::from_ref(*range))
                                        .is_empty())
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    selected.as_slice()
                } else {
                    ranges
                };
                let origin = layout.page_origins[index];
                let clip = Rect::new(
                    0.0,
                    f64::from(origin),
                    f64::from(page.width()),
                    f64::from(origin + layout.page_heights[index]),
                );
                let mut fragment = page.source_highlight_path_in(ranges, clip);
                fragment.apply_affine(Affine::translate((
                    0.0,
                    f64::from(top - viewport.offset_y - origin),
                )));
                path.extend(fragment.elements().iter().copied());
            }
            if !path.is_empty() {
                let rect = path.bounding_box();
                bounds = Some(bounds.map_or(rect, |previous| previous.union(rect)));
                scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &path);
            }
        };
        for highlight in &self.highlights {
            if highlight.note.is_none() {
                paint(&highlight.ranges, ANNOTATION_MARK_COLOR, false, false, true);
            }
        }
        if let Some(mark) = &self.focused_mark {
            paint(&mark.ranges, mark.color(), false, false, true);
        }
        if let Some(selection) = &self.selection {
            paint(&selection.ranges, TEXT_SELECTION_COLOR, false, false, false);
        }
        if self.focus_background_highlight()
            && focus_unit_activation_visible(
                self.selection.is_some(),
                self.focus_selection_anchor.is_some(),
            )
            && let Some(unit) = self.focus_units.get(self.focus_unit_index)
            && !unit.rectangular_activation
        {
            paint(
                &unit.paint_ranges,
                TEXT_SELECTION_COLOR,
                unit.is_table,
                unit.is_image,
                false,
            );
        }
        let thought_stroke = vello::kurbo::Stroke::new(1.0).with_dashes(0.0, [3.0, 2.0]);
        let thought_color = Color::from_rgba8(0x8c, 0x8c, 0x8e, 0xff);
        for highlight in &self.highlights {
            if highlight.note.is_none() {
                continue;
            }
            for index in layout.geometry_pages(&highlight.ranges) {
                let top = layout.page_tops[index] + padding;
                if top + layout.page_heights[index] <= viewport.offset_y
                    || top >= viewport.offset_y + viewport.size.y
                {
                    continue;
                }
                let page = &layout.pages[index].page;
                let origin = layout.page_origins[index];
                let clip_top = f64::from(origin);
                let clip_bottom = f64::from(origin + layout.page_heights[index]);
                let dy = f64::from(top - viewport.offset_y - origin);
                for r in page.source_rects(&page.source_mark_text_ranges(&highlight.ranges)) {
                    if r.y1 <= clip_top || r.y0 >= clip_bottom {
                        continue;
                    }
                    let y = r.y1 + dy;
                    let line = vello::kurbo::Line::new((r.x0, y), (r.x1, y));
                    let line_rect = Rect::new(r.x0, y - 1.0, r.x1, y + 1.0);
                    bounds = Some(bounds.map_or(line_rect, |prev| prev.union(line_rect)));
                    scene.stroke(&thought_stroke, Affine::IDENTITY, thought_color, None, &line);
                }
            }
        }
        bounds.unwrap_or(Rect::ZERO)
    }

    pub(super) fn paint_scroll_backdrop(
        &self,
        scene: &mut Scene,
        viewport: super::super::ScrollViewportState,
        content_padding: f32,
    ) -> Rect {
        let mut bounds: Option<Rect> = None;
        if let Some((rect, color)) = self.focus_list_backdrop() {
            let background = RoundedRect::from_rect(
                Rect::new(
                    f64::from(rect.left()),
                    f64::from(rect.top() + content_padding - viewport.offset_y),
                    f64::from(rect.right()),
                    f64::from(rect.bottom() + content_padding - viewport.offset_y),
                ),
                7.0,
            );
            bounds = Some(background.bounding_box());
            scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &background);
        }
        if self.focus_background_highlight()
            && focus_unit_activation_visible(
                self.selection.is_some(),
                self.focus_selection_anchor.is_some(),
            )
            && let Some(group) = self
                .focus_units
                .get(self.focus_unit_index)
                .and_then(|u| u.list_group.as_ref())
            && group.split
        {
            let rect = group.rect;
            let background = RoundedRect::from_rect(
                Rect::new(
                    f64::from(rect.left()),
                    f64::from(rect.top() + content_padding - viewport.offset_y),
                    f64::from(rect.right()),
                    f64::from(rect.bottom() + content_padding - viewport.offset_y),
                ),
                7.0,
            );
            let neutral = focus_list_group_color();
            let rect = background.bounding_box();
            bounds = Some(bounds.map_or(rect, |previous| previous.union(rect)));
            scene.fill(Fill::NonZero, Affine::IDENTITY, neutral, None, &background);
        }
        if self.focus_background_highlight()
            && focus_unit_activation_visible(
                self.selection.is_some(),
                self.focus_selection_anchor.is_some(),
            )
            && let Some(rect) = self
                .focus_units
                .get(self.focus_unit_index)
                .and_then(|unit| unit.rectangular_activation_rect)
        {
            let background = RoundedRect::from_rect(
                Rect::new(
                    f64::from(rect.left()),
                    f64::from(rect.top() + content_padding - viewport.offset_y),
                    f64::from(rect.right()),
                    f64::from(rect.bottom() + content_padding - viewport.offset_y),
                ),
                7.0,
            );
            let color = self
                .focus_units
                .get(self.focus_unit_index)
                .map_or_else(focus_block_activation_color, |unit| {
                    focus_unit_activation_color(unit.structured_activation)
                });
            let rect = background.bounding_box();
            bounds = Some(bounds.map_or(rect, |previous| previous.union(rect)));
            scene.fill(Fill::NonZero, Affine::IDENTITY, color, None, &background);
        }
        bounds.unwrap_or(Rect::ZERO)
    }

    pub(super) fn focus_list_backdrop(&self) -> Option<(egui::Rect, Color)> {
        if !self.is_focus_mode()
            || self.focus_style != crate::preferences::FocusStyle::SurroundingDim
        {
            return None;
        }
        let group = self.focus_units.get(self.focus_unit_index)?.list_group.as_ref()?;
        if !group.share_notes || !group.split {
            return None;
        }
        // Reuse the highlight mode's oversized-list backdrop, rather than the
        // active item's green tint. Preserve this backdrop when dimming ink.
        let paper = self.reader.style().background;
        let tint = focus_list_group_color().to_rgba8();
        let mix = |paper: u8, tint_channel: u8| {
            ((u32::from(paper) * (255 - u32::from(tint.a))
                + u32::from(tint_channel) * u32::from(tint.a) + 127) / 255) as u8
        };
        Some((group.rect, Color::from_rgb8(
            mix(paper.red, tint.r), mix(paper.green, tint.g), mix(paper.blue, tint.b),
        )))
    }

    pub(super) fn paint_scroll_bridges(
        &self,
        scene: &mut Scene,
        layout: &super::super::ScrollSectionLayout,
        viewport: super::super::ScrollViewportState,
        content_padding: f32,
    ) -> Rect {
        let mut bounds: Option<Rect> = None;
        for bridge in &layout.quote_bridges {
            let top = bridge.top + content_padding - viewport.offset_y;
            let bottom = bridge.bottom + content_padding - viewport.offset_y;
            if bottom < 0.0 || top > viewport.size.y {
                continue;
            }
            let rect = Rect::new(
                f64::from(bridge.style.x),
                f64::from(top - 0.5),
                f64::from(bridge.style.x + bridge.style.width),
                f64::from(bottom + 0.5),
            );
            bounds = Some(bounds.map_or(rect, |previous| previous.union(rect)));
            scene.fill(
                Fill::NonZero,
                Affine::IDENTITY,
                bridge.style.color,
                None,
                &Rect::new(
                    f64::from(bridge.style.x),
                    f64::from(top - 0.5),
                    f64::from(bridge.style.x + bridge.style.width),
                    f64::from(bottom + 0.5),
                ),
            );
        }
        bounds.unwrap_or(Rect::ZERO)
    }

    pub(super) fn scroll_page_layers(&mut self, entry: &ReaderSectionPage) -> Arc<PageSceneLayers> {
        let key = PageSceneKey {
            section: entry.position.section_index,
            segment: entry.position.segment_index,
            page: entry.position.page_index,
        };
        if let Some(layers) = self.page_scenes.get(&key).cloned() {
            self.touch_page_scene(key);
            return layers;
        }

        let underlay = Scene::new();
        let mut content = Scene::new();
        entry
            .page
            .paint_non_image_content_at(&mut VelloScene::new(&mut content), 0.0);
        let layers = Arc::new(PageSceneLayers {
            generation: NEXT_LAYER_ID.fetch_add(1, Ordering::Relaxed),
            underlay: Arc::new(underlay),
            content: Arc::new(content),
            images: Arc::from([]),
        });
        self.page_scenes.insert(key, Arc::clone(&layers));
        self.touch_page_scene(key);
        self.trim_page_scenes(key, PAGE_SCENE_CACHE_CAPACITY);
        layers
    }

    pub(super) fn page_scene_layers(&mut self) -> Arc<PageSceneLayers> {
        let key = PageSceneKey {
            section: self.snapshot.location.section_index,
            segment: self.snapshot.location.segment_index,
            page: self.snapshot.location.page_index,
        };
        if let Some(layers) = self.page_scenes.get(&key).cloned() {
            self.touch_page_scene(key);
            return layers;
        }

        let mut underlay = Scene::new();
        let mut content = Scene::new();
        match self.reader.current_spread() {
            Ok(spread) => {
                let mut underlay_bridge = VelloScene::new(&mut underlay);
                spread.primary.paint_background(&mut underlay_bridge);

                let mut content_bridge = VelloScene::new(&mut content);
                spread
                    .primary
                    .paint_non_image_content_at(&mut content_bridge, spread.primary_offset_x);
                if let Some(secondary) = spread.secondary {
                    secondary
                        .paint_non_image_content_at(&mut content_bridge, spread.secondary_offset_x);
                }
            }
            Err(error) => {
                self.error = Some(format!("组合双页失败：{error}"));
                self.reader
                    .current_page()
                    .paint_background(&mut VelloScene::new(&mut underlay));
                self.reader
                    .current_page()
                    .paint_non_image_content_at(&mut VelloScene::new(&mut content), 0.0);
            }
        }
        let layers = Arc::new(PageSceneLayers {
            generation: NEXT_LAYER_ID.fetch_add(1, Ordering::Relaxed),
            underlay: Arc::new(underlay),
            content: Arc::new(content),
            images: Arc::from([]),
        });
        self.page_scenes.insert(key, Arc::clone(&layers));
        self.touch_page_scene(key);
        let cache_capacity = match self.format {
            BookFormat::Pdf => PDF_PAGE_SCENE_CACHE_CAPACITY,
            _ => PAGE_SCENE_CACHE_CAPACITY,
        };
        self.trim_page_scenes(key, cache_capacity);
        layers
    }

    pub(crate) fn page_scene_cache_bytes(&self) -> usize {
        let mut images = HashSet::new();
        self.page_scenes
            .values()
            .map(|layers| {
                scene_encoding_bytes(&layers.underlay)
                    + scene_encoding_bytes(&layers.content)
                    + layers
                        .images
                        .iter()
                        .filter(|image| images.insert(image.data.id()))
                        .map(|image| image.data.len())
                        .sum::<usize>()
            })
            .sum()
    }

    fn trim_page_scenes(&mut self, active: PageSceneKey, capacity: usize) {
        // Bounded scan permits a single active scene to exceed the soft limit.
        for _ in 0..self.page_scene_lru.len() {
            if self.page_scenes.len() <= capacity
                && self.page_scene_cache_bytes() <= PAGE_SCENE_CACHE_BUDGET
            {
                break;
            }
            let Some(oldest) = self.page_scene_lru.pop_front() else {
                break;
            };
            if oldest == active {
                self.page_scene_lru.push_back(oldest);
            } else {
                self.page_scenes.remove(&oldest);
            }
        }
    }

    pub(super) fn paint_page_overlays(
        &self,
        page: &PageDisplayList,
        scene: &mut VelloScene<'_>,
        offset_x: f32,
    ) {
        let focus_unit = self
            .is_focus_mode()
            .then(|| self.focus_units.get(self.focus_unit_index))
            .flatten();
        let activation_visible = self.focus_background_highlight()
            && focus_unit_activation_visible(
                self.selection.is_some(),
                self.focus_selection_anchor.is_some(),
            );
        if let Some(unit) = focus_unit.filter(|unit| {
            activation_visible && unit.rectangular_activation && !self.is_scroll_mode()
        }) {
            page.paint_source_block_background(
                scene,
                &unit.paint_ranges,
                focus_unit_activation_color(unit.structured_activation),
                offset_x,
            );
        }
        use anyrender::PaintScene as _;
        let thought_stroke = vello::kurbo::Stroke::new(1.0).with_dashes(0.0, [3.0, 2.0]);
        let thought_color = Color::from_rgba8(0x8c, 0x8c, 0x8e, 0xff);
        for highlight in &self.highlights {
            if highlight.note.is_some() {
                for r in page.source_rects(&page.source_mark_text_ranges(&highlight.ranges)) {
                    let line = vello::kurbo::Line::new(
                        (r.x0 + f64::from(offset_x), r.y1),
                        (r.x1 + f64::from(offset_x), r.y1),
                    );
                    scene.stroke(&thought_stroke, Affine::IDENTITY, thought_color, None, &line);
                }
            } else {
                page.paint_source_ranges(scene, &page.source_mark_text_ranges(&highlight.ranges), ANNOTATION_MARK_COLOR, offset_x);
            }
        }
        if let Some(mark) = &self.focused_mark {
            page.paint_source_ranges(scene, &page.source_mark_text_ranges(&mark.ranges), mark.color(), offset_x);
        }
        if let Some(selection) = &self.selection {
            page.paint_source_ranges(scene, &selection.ranges, TEXT_SELECTION_COLOR, offset_x);
        }
        if let Some(unit) = focus_unit
            && activation_visible
            && !unit.rectangular_activation
        {
            if unit.is_table {
                page.paint_source_table_annotations(
                    scene,
                    &unit.paint_ranges,
                    TEXT_SELECTION_COLOR,
                    offset_x,
                );
            } else if unit.is_image {
                // Retain caption activation, but give source-backed formula
                // rasters the same outline-only treatment as block images.
                let text_ranges = unit
                    .paint_ranges
                    .iter()
                    .filter(|range| {
                        page.image_source_rects(std::slice::from_ref(*range))
                            .is_empty()
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                page.paint_source_ranges(scene, &text_ranges, TEXT_SELECTION_COLOR, offset_x);
            } else {
                page.paint_source_ranges(scene, &unit.paint_ranges, TEXT_SELECTION_COLOR, offset_x);
            }
        }
    }

    pub(super) fn paint_page_foreground(
        &self,
        page: &PageDisplayList,
        scene: &mut VelloScene<'_>,
        offset_x: f32,
    ) {
        if self.is_focus_mode()
            && let Some(unit) = self.focus_units.get(self.focus_unit_index)
        {
            let active = self
                .ui
                .focus_footnotes_visible
                .then_some(())
                .and(self.active_footnote_reference.as_ref())
                .map(|(source, number)| {
                    let color = active_footnote_marker_color();
                    (
                        source,
                        *number,
                        Color::from_rgba8(color.r(), color.g(), color.b(), 255),
                    )
                });
            let ranges = unit
                .list_group
                .as_ref()
                .map_or(&unit.paint_ranges, |group| &group.paint_ranges);
            // Both indicators are foreground paint with one color, so green
            // activation and annotation fills cannot tint either of them.
            let body_color = {
                let text = crate::ui::palette().text;
                Color::from_rgba8(text.r(), text.g(), text.b(), 255)
            };
            page.paint_focus_unfocused_links_at(scene, &unit.paint_ranges, body_color, offset_x);
            page.paint_focus_footnote_icons_with_unfocused(
                scene,
                ranges,
                focus_footnote_icon_color(),
                Some(body_color),
                active,
                offset_x,
            );
            page.paint_focus_footnote_activation_bars(scene, ranges, active, offset_x);
        } else if !self.is_focus_mode() {
            page.paint_all_footnote_icons(scene, focus_footnote_icon_color(), offset_x);
        }
        if self.focus_background_highlight()
            && focus_unit_activation_visible(
                self.selection.is_some(),
                self.focus_selection_anchor.is_some(),
            )
            && let Some(unit) = self
                .focus_units
                .get(self.focus_unit_index)
                .filter(|unit| unit.is_table)
        {
            page.paint_source_table_borders(
                scene,
                &unit.paint_ranges,
                focus_block_border_color(),
                offset_x,
            );
        }
        // Saved marks stay visible while this grid also has green focus activation.
        for highlight in &self.highlights {
            page.paint_source_mark_table_borders(scene, &highlight.ranges,
                Color::from_rgba8(96, 165, 250, 255), offset_x);
        }
        if let Some(mark) = &self.focused_mark {
            page.paint_source_mark_table_borders(scene, &mark.ranges, mark.color().with_alpha(1.0), offset_x);
        }
    }

    fn touch_page_scene(&mut self, key: PageSceneKey) {
        if let Some(position) = self.page_scene_lru.iter().position(|entry| *entry == key) {
            self.page_scene_lru.remove(position);
        }
        self.page_scene_lru.push_back(key);
    }

    pub(in crate::reader) fn bump_scene_revision(&mut self) {
        self.scene_revision = self.scene_revision.wrapping_add(1);
    }

    pub(in crate::reader) fn invalidate_page_scenes(&mut self) {
        self.page_scenes.clear();
        self.page_scene_lru.clear();
        self.scroll_section = None;
        self.bump_scene_revision();
    }

    pub(in crate::reader) fn invalidate_page_scene(&mut self, position: ReaderPosition) {
        evict_page_scene(&mut self.page_scenes, &mut self.page_scene_lru, position);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_focus_cards_reuse_the_text_highlight_fill() {
        assert_eq!(focus_unit_activation_color(true), TEXT_SELECTION_COLOR);
        assert_ne!(focus_unit_activation_color(false), TEXT_SELECTION_COLOR);
    }

    #[test]
    fn semantic_multi_selection_suppresses_the_duplicate_focus_fill() {
        assert!(focus_unit_activation_visible(false, false));
        assert!(focus_unit_activation_visible(true, false));
        assert!(focus_unit_activation_visible(false, true));
        assert!(!focus_unit_activation_visible(true, true));
    }

    #[test]
    fn evicting_an_image_page_removes_only_its_cached_scene() {
        let image_page = ReaderPosition {
            section_index: 2,
            segment_index: 1,
            page_index: 3,
        };
        let text_page = ReaderPosition {
            page_index: 4,
            ..image_page
        };
        let image_key = PageSceneKey {
            section: image_page.section_index,
            segment: image_page.segment_index,
            page: image_page.page_index,
        };
        let text_key = PageSceneKey {
            section: text_page.section_index,
            segment: text_page.segment_index,
            page: text_page.page_index,
        };
        let mut scenes = HashMap::from([(image_key, "image"), (text_key, "text")]);
        let mut lru = VecDeque::from([image_key, text_key]);

        assert!(evict_page_scene(&mut scenes, &mut lru, image_page));
        assert!(!scenes.contains_key(&image_key));
        assert_eq!(scenes.get(&text_key), Some(&"text"));
        assert_eq!(lru, VecDeque::from([text_key]));
        assert!(!evict_page_scene(&mut scenes, &mut lru, image_page));
        assert_eq!(lru, VecDeque::from([text_key]));
    }

    #[test]
    fn every_scene_with_images_refreshes_the_vello_atlas() {
        let image = ImageData {
            data: peniko::Blob::new(Arc::new(vec![255, 255, 255, 255])),
            format: peniko::ImageFormat::Rgba8,
            alpha_type: peniko::ImageAlphaType::Alpha,
            width: 1,
            height: 1,
        };

        assert!(!ReaderScene::new(Scene::new(), Arc::from([])).refresh_image_atlas);
        assert!(ReaderScene::new(Scene::new(), vec![image].into()).refresh_image_atlas);
    }
}
