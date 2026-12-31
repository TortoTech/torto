//! Bounded retained scroll strips; gesture frames translate pixels and overlays independently.
mod fixed;
mod tiles;

use crate::*;
use anyrender::PaintScene;
use kurbo::{Affine, Rect as KRect};
use peniko::{Color, Fill};
use rebook_reader::ReaderPosition;
use rebook_app_core::highlights::HighlightRepository;
use rebook_app_core::highlights::selection::{HighlightMatch, has_highlight};
use rebook_renderer::PageDisplayList;
#[derive(Clone)]
pub(crate) struct Slice {
    pub position: ReaderPosition,
    pub page: Arc<PageDisplayList>,
    pub top: f32,
    pub origin: f32,
    pub scale: f32,
    pub left: f32,
    pub height: f32,
}
pub(crate) fn position(s: &ReaderState) -> ReaderPosition {
    let l = s.session.snapshot().location;
    ReaderPosition {
        section_index: l.section_index,
        segment_index: l.segment_index,
        page_index: l.page_index,
    }
}
/// Durable locators may point to the beginning of a paragraph spanning pages.
/// Temporary peeks must restore the exact logical page as well as the source.
pub(crate) fn restore_position(s: &mut ReaderState, locator: &rebook_publication::LocatorV1, position: ReaderPosition) -> Result<()> {
    s.session.restore_locator(locator).map_err(error)?;
    s.session.set_visible_position(position).map_err(error)?;
    Ok(())
}
fn extent(page: &PageDisplayList) -> (f32, f32) {
    let top = page.content_top().unwrap_or(0.0);
    (
        top,
        (page.content_bottom().unwrap_or(page.height() as f32) - top).max(1.0),
    )
}
pub(crate) fn current_extent(s: &ReaderState) -> (f32, f32) {
    let position = position(s);
    let page = s.session.current_page();
    // Use the same semantic crops as desktop, including units sharing a spine.
    let entry = s.session.cached_reading_unit_pages().into_iter().find(|p| p.position == position);
    let top = entry.as_ref().and_then(|p| p.visible_top).or_else(|| page.content_top()).unwrap_or(0.0);
    let bottom = entry.as_ref().and_then(|p| p.visible_bottom).or_else(|| page.content_bottom()).unwrap_or(page.height() as f32);
    (top, (bottom-top).max(1.0))
}
fn unit_key(s: &mut ReaderState) -> (std::ops::Range<usize>, usize) {
    (s.session.current_reading_unit_sections(), s.session.reading_unit_location().index)
}
fn step(s: &mut ReaderState, forward: bool) -> Result<bool> {
    let original = s.session.current_locator();
    let old = position(s);
    let unit = unit_key(s);
    s.session
        .turn_page(if forward {
            PageDirection::Next
        } else {
            PageDirection::Previous
        })
        .map_err(error)?;
    // Raw logical turns leave the semantic cursor untouched. Synchronize it
    // before comparing units, especially two TOC fragments in the same spine.
    s.session.set_visible_position(position(s)).map_err(error)?;
    if unit_key(s) != unit {
        restore_position(s, &original, old)?;
        return Ok(false);
    }
    Ok(position(s) != old)
}
fn center(s: &mut ReaderState) -> Result<()> {
    let mut units = interactions::focus_units(s)?;
    if let Some(anchor) = s.focus_anchor.clone() {
        // A paragraph can span logical pages. Keep the restored continuation
        // when it already belongs to the focused block instead of jumping to
        // the block's opening page after a font change.
        if !units.iter().any(|u| {
            u.ranges
                .iter()
                .any(|r| r.start.spine == anchor.start.spine && r.start.node == anchor.start.node)
        }) {
            s.session.go_to_source(&anchor.start).map_err(error)?;
            units = interactions::focus_units(s)?;
        }
    }
    let unit = s
        .focus_anchor
        .as_ref()
        .and_then(|a| {
            units.iter().find(|u| {
                u.ranges
                    .iter()
                    .any(|r| r.start.spine == a.start.spine && r.start.node == a.start.node)
            })
        })
        .or_else(|| units.first());
    if let Some(unit) = unit {
        let rect = unit.navigation_bounds().expect("focus body geometry");
        let top = rect.y;
        let bottom = rect.y + rect.height;
        let height = s.session.viewport().height as f32;
        let origin = current_extent(s).0;
        s.scroll_offset = if bottom - top > height * 0.8 {
            top - origin - 32.0
        } else {
            (top + bottom) / 2.0 - origin - height / 2.0
        };
        s.focus_anchor = unit.ranges.first().cloned();
    }
    s.scroll_center = false;
    Ok(())
}
fn window(s: &mut ReaderState, lower: f32, upper: f32) -> Result<Vec<Slice>> {
    let original = s.session.current_locator();
    let original_position = position(s);
    let current = s.session.current_page_arc();
    let (origin, height) = current_extent(s);
    let mut slices = vec![Slice {
        position: position(s),
        page: current,
        top: -s.scroll_offset,
        origin,
        scale: 1.,
        left: 0.,
        height,
    }];
    for _ in 0..3 {
        if slices[0].top <= lower {
            break;
        }
        if !step(s, false)? {
            break;
        }
        let page = s.session.current_page_arc();
        let (origin, height) = current_extent(s);
        let gap = slices[0].page.leading_gap();
        let top = slices[0].top - height - gap;
        slices.insert(
            0,
            Slice {
                position: position(s),
                page,
                top,
                origin,
                scale: 1.,
                left: 0.,
                height: height + gap,
            },
        );
    }
    restore_position(s, &original, original_position)?;
    let mut cursor = -s.scroll_offset + height;
    let mut extra = false;
    while slices.len() < 8 {
        if cursor >= upper {
            if extra {
                break;
            }
            extra = true;
        }
        if !step(s, true)? {
            break;
        }
        let page = s.session.current_page_arc();
        let (origin, height) = current_extent(s);
        let gap = page.leading_gap();
        if let Some(last) = slices.last_mut() {
            last.height += gap;
        }
        cursor += gap;
        slices.push(Slice {
            position: position(s),
            page,
            top: cursor,
            origin,
            scale: 1.,
            left: 0.,
            height,
        });
        cursor += height;
    }
    restore_position(s, &original, original_position)?;
    Ok(slices)
}
pub(crate) fn map_touch(s: &mut ReaderState, x: f32, y: f32) -> Result<(f32, f32)> {
    if !s.scrolling() {
        return Ok((x, y));
    }
    if let Some(slice) = s
        .scroll_slices
        .iter()
        .find(|p| y >= p.top && y <= p.top + p.height)
        .cloned()
    {
        let local = (y - slice.top)/slice.scale + slice.origin;
        if position(s) != slice.position {
            if s.vertical() {
                s.session.set_scroll_position(&slice.entry()).map_err(error)?;
            } else if s.session.set_visible_position(slice.position).is_err() {
                s.session
                    .go_to_section(slice.position.section_index)
                    .map_err(error)?;
                s.session
                    .set_visible_position(slice.position)
                    .map_err(error)?;
            }
            s.scroll_offset = -slice.top;
        }
        Ok((x / slice.scale + slice.left, local))
    } else {
        if s.vertical() { return Ok((-1., -1.)); }
        Ok((x, y + s.scroll_offset + current_extent(s).0))
    }
}
/// Selection coordinates snap to text in the visible strip, including its
/// padding and inter-page whitespace. Exact activation/link taps stay separate.
pub(crate) fn hit(
    s: &mut ReaderState,
    x: f32,
    y: f32,
    exact: bool,
) -> Result<Option<rebook_reader::ReaderTextHit>> {
    if !s.scrolling() {
        return s.session.hit_test_current_spread(x, y, exact).map_err(error);
    }
    let height=s.session.viewport().height as f32;
    let mut slices=s.scroll_slices.iter()
        .filter(|p| if exact {y>=p.top&&y<=p.top+p.height} else {p.top<height&&p.top+p.height>0.0})
        .cloned().collect::<Vec<_>>();
    let distance=|p:&Slice| (p.top-y).max(y-p.top-p.height).max(0.0);
    slices.sort_by(|a,b|distance(a).total_cmp(&distance(b)));
    for slice in slices {
        let local_y=(y-slice.top).clamp(0.,slice.height)/slice.scale+slice.origin;
        if let Some(hit)=s.session.hit_test_page(slice.position,x/slice.scale+slice.left,local_y,exact).map_err(error)? {
            return Ok(Some(hit));
        }
    }
    Ok(None)
}

pub(crate) fn selected(s: &ReaderState) -> Result<Option<SelectedText>> {
    let Some(selected) = s.selected.as_ref() else {return Ok(None)};
    let bounds = if s.scrolling() {
        s.scroll_slices
            .iter()
            .flat_map(|slice| {
                slice
                    .page
                    .source_rects(&selected.ranges)
                    .into_iter()
                    .map(move |r| slice.rect(r))
            })
            .collect()
    } else {
        selected
            .rects
            .iter()
            .map(|r| Rect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
            .collect()
    };
    let saved=s.store.highlights_for_book(&s.book_id).map_err(error)?;
    Ok(Some(SelectedText {
        text: selected.text.clone(),
        bounds,
        highlighted: has_highlight(&saved, &selected.ranges, HighlightMatch::Contains),
    }))
}
pub(crate) fn visible_ranges(s: &ReaderState) -> Vec<SourceRange> {
    if !s.scrolling() {
        return Vec::new();
    }
    let h = s.session.viewport().height as f32;
    s.scroll_slices
        .iter()
        .flat_map(|p| {
            p.page.content_sources().into_iter().filter(move |r| {
                p.page
                    .source_block_bounds(std::slice::from_ref(r))
                    .iter()
                    .any(|b| {
                        (b.y1 as f32-p.origin)*p.scale+p.top > 0.0 && (b.y0 as f32-p.origin)*p.scale+p.top < h
                    })
            })
        })
        .collect()
}
// One retained strip per reader. Native pixels and the Android bitmap each use
// at most 24 MiB (or the existing single-viewport allowance for huge screens).
const RASTER_BUDGET: usize = 24 * 1024 * 1024;
pub(crate) struct Cache {
    fixed_pages: Option<Box<fixed::Pages>>,
    refill_seconds: f32,
    raster: Arc<MobilePage>,
    sensitive: std::collections::HashSet<u64>,
    colored: Option<Vec<u64>>,
    distance: f64,
    top: f32,
    height: f32,
    slices: Vec<Slice>,
    marks: Option<(Vec<Rect>, Vec<Rect>)>,
    min: Option<f32>,
    max: Option<f32>,
    units: Vec<interactions::FocusUnit>,
    regions: Vec<TextRegion>,
    underlay_fills: Vec<UnderlayFill>,
}
impl Cache {
    fn prepare_fixed(&mut self, s: &mut ReaderState) {
        if let Some(pages) = &mut self.fixed_pages {
            pages.prepare(s, &self.slices, self.top, fixed::Preparation::Paint { width: self.raster.width() });
        }
    }
    fn covers(&self, distance: f64, viewport: f32, velocity: f32) -> bool {
        let delta = (distance - self.distance) as f32;
        if self.raster.tiles.is_empty() {
            let guard = (-self.top * 0.2).min(64.0);
            return delta >= self.top + guard && delta + viewport <= self.top + self.height - guard;
        }
        // Refill on the moving side only. Allow for the next coalesced
        // request and the time to draw, copy and upload the incoming tile.
        let margin = ((self.height - viewport) * 0.5).max(0.);
        let ahead = if self.fixed_pages.is_some() {
            fixed::lead(velocity, self.refill_seconds, margin)
        } else {
            (velocity * 0.085).clamp(-margin * 0.5, margin * 0.5)
        };
        let guard = margin * 0.23;
        // Only suppress prefetch when the actual edge fits inside the raster.
        // The surrounding layout can include an extra page above the strip.
        let end = self.top + self.height - viewport;
        let back = if self.min.is_some_and(|min| min >= self.top) {
            0.
        } else {
            guard + (-ahead).max(0.)
        };
        let front = if self.max.is_some_and(|max| max <= end) {
            0.
        } else {
            guard + ahead.max(0.)
        };
        delta >= self.top + back && delta <= end - front
    }
}
pub(crate) fn context_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
pub(crate) fn invalidate(s: &mut ReaderState) {
    s.scroll_cache = None;
    s.scroll_slices.clear();
    s.scroll_distance = 0.0;
    s.scroll_context = context_id();
}
fn shift_bounds(bounds: &mut [Rect], delta: f32) {
    for r in bounds {
        r.y -= delta;
    }
}
fn bounds(unit: &interactions::FocusUnit) -> (f32, f32) {
    let rect=unit.navigation_bounds().expect("focus body geometry");
    (rect.y,rect.y+rect.height)
}
pub(crate) fn active(s: &ReaderState) -> usize {
    active_in(s, &s.focus_units)
}

fn active_in(s: &ReaderState, units: &[interactions::FocusUnit]) -> usize {
    s.focus_anchor
        .as_ref()
        .and_then(|a| {
            units.iter().position(|u| {
                u.ranges
                    .iter()
                    .any(|r| r.start.spine == a.start.spine && r.start.node == a.start.node)
            })
        })
        .unwrap_or_else(|| {
            units
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let distance = |u: &interactions::FocusUnit| {
                        let (a, b) = bounds(u);
                        ((a + b) / 2.0 - s.session.viewport().height as f32 / 2.0).abs()
                    };
                    distance(a).total_cmp(&distance(b))
                })
                .map_or(0, |(i, _)| i)
        })
}
fn destination(s: &ReaderState, index: usize, forward: bool) -> Option<(usize, FocusTarget)> {
    let height = s.session.viewport().height as f32;
    let (top, bottom) = bounds(s.focus_units.get(index)?);
    if bottom - top > height - 64.0 {
        let lines = s.focus_units[index].lines.iter().map(|r| r.y-32.0).collect::<Vec<_>>();
        if let Some(delta) = rebook_app_core::focus_navigation::line_aligned_overflow_target(
            0.0,
            top - 32.0,
            bottom - height + 32.0,
            height * 0.7,
            forward,
            &lines,
        ) {
            return Some((
                index,
                FocusTarget {
                    delta,
                    bounds: s.focus_units[index].paint_bounds(),
                    list_backdrop: s.focus_units[index].list_backdrop(s),
                },
            ));
        }
    }
    let next = if forward {
        index.checked_add(1).filter(|i| *i < s.focus_units.len())?
    } else {
        index.checked_sub(1)?
    };
    let (top, bottom) = bounds(&s.focus_units[next]);
    let delta = if bottom - top > height - 64.0 {
        if forward {
            top - 32.0
        } else {
            bottom - height + 32.0
        }
    } else {
        (top + bottom) / 2.0 - height / 2.0
    };
    Some((
        next,
        FocusTarget {
            delta,
            bounds: s.focus_units[next].paint_bounds(),
            list_backdrop: s.focus_units[next].list_backdrop(s),
        },
    ))
}
fn strip_size(s: &ReaderState) -> (u32, u32, f32, f32) {
    let v = s.session.viewport();
    let scale = v.raster_scale;
    let width = (v.width as f32 * scale).ceil() as u32;
    let viewport = (v.height as f32 * scale).ceil() as u32;
    let height = (RASTER_BUDGET / (width as usize * 4))
        .max(viewport as usize)
        .min(viewport as usize * 3) as u32;
    let pad = (height - viewport) / 2;
    (
        width,
        viewport + 2 * pad,
        -(pad as f32) / scale,
        (viewport + 2 * pad) as f32 / scale,
    )
}
// Focus geometry and the dimming mask move on the host. A retained strip
// only changes when an image, accent link or reference gains/loses focus.
fn colored_owners(
    unit: Option<&interactions::FocusUnit>,
    sensitive: &std::collections::HashSet<u64>,
) -> Option<Vec<u64>> {
    let unit = unit?;
    Some(
        unit.ranges
            .iter()
            .map(rebook_publication::source_block_identity)
            .filter(|id| sensitive.contains(id))
            .collect(),
    )
}

fn build_cache(s: &mut ReaderState, mut previous: Option<Cache>, velocity: f32) -> Result<Cache> {
    let start = std::time::Instant::now();
    let mut fixed_pages = if s.vertical() && s.session.book().is_fixed_canvas() {
        Some(previous.as_mut()
            .and_then(|old| old.fixed_pages.take())
            .unwrap_or_default())
    } else {
        None
    };
    let mut refill_seconds = previous.as_ref().map_or(0.085, |old| old.refill_seconds);
    let (width, height, mut top, mut logical_height) = strip_size(s);
    let v = s.session.viewport();
    let scale = v.raster_scale;
    let viewport = (v.height as f32 * scale).ceil() as u32;
    let plan = s.vertical().then(|| {
        let mut strip = tiles::Strip::plan(height, viewport, scale, s.scroll_distance, previous.as_ref());
        if fixed_pages.is_some() && previous.is_some() {
            strip.bias(viewport, scale, velocity, refill_seconds);
        }
        strip
    });
    if let Some(strip) = &plan {
        top = strip.top;
        logical_height = strip.height as f32 / scale;
    }
    let vertical::Window {slices, min, max} = if s.vertical() {
        vertical::window(s, top, top + logical_height)?
    } else {
        vertical::Window {slices:window(s, top, top + logical_height)?,min:None,max:None}
    };
    if let Some(pages) = &mut fixed_pages {
        pages.prepare(s, &slices, top, fixed::Preparation::Layout);
    }
    let specs=if s.focus() {interactions::focus_specs(s)?} else {vec![]};
    let mut units = Vec::<interactions::FocusUnit>::new();
    let mut regions = Vec::new();
    for p in &slices {
        for mut unit in interactions::focus_units_on(&specs, &p.page) {
            shift_bounds(&mut unit.bounds, p.origin - p.top);
            shift_bounds(&mut unit.lines, p.origin - p.top);
            shift_bounds(&mut unit.headings, p.origin - p.top);
            if let Some(old) = units.iter_mut().find(|u| u.ranges == unit.ranges) {
                old.bounds.extend(unit.bounds);
                old.lines.extend(unit.lines);
                old.headings.extend(unit.headings);
            } else {
                units.push(unit);
            }
        }
        for fragment in s
            .session
            .cached_visible_text_fragments_for_pages(&[p.position])
        {
            let rects = p.page.source_rects(std::slice::from_ref(&fragment.range));
            if rects.is_empty() {
                continue;
            }
            regions.push(TextRegion {
                text: fragment.text,
                source: serde_json::to_string(&fragment.range).map_err(error)?,
                bounds: rects
                    .into_iter()
                    .map(|r| p.rect(r))
                    .collect(),
            });
        }
    }
    let transparent = s.session.book().metadata.layout
        != rebook_publication::RenditionLayout::PrePaginated;
    let mut underlay_fills = Vec::new();
    if transparent {
        for (index, p) in slices.iter().enumerate() {
            if p.top > top + logical_height || p.top + p.height < top {
                continue;
            }
            if let Some(next) = slices.get(index + 1) {
                if let Some(bridge) = p.page.quote_bridge_to(&next.page) {
                    let bottom = p.top + extent(&p.page).1;
                    let rgba = bridge.color.to_rgba8();
                    let argb = (u32::from(rgba.a) << 24)
                        | (u32::from(rgba.r) << 16)
                        | (u32::from(rgba.g) << 8)
                        | u32::from(rgba.b);
                    let h = (next.top - bottom).max(0.0);
                    if h > 0.0 {
                        underlay_fills.push(UnderlayFill {
                            x: bridge.x,
                            y: bottom,
                            width: bridge.width,
                            height: h,
                            radius: 0.0,
                            color: argb,
                        });
                    }
                }
            }
            let slice_bottom = p.top + p.height;
            for fill in p.page.underlay_fills() {
                let y0 = (fill.y + p.top - p.origin).max(p.top);
                let y1 = (fill.y + fill.height + p.top - p.origin).min(slice_bottom);
                if y1 > y0 {
                    underlay_fills.push(UnderlayFill {
                        x: fill.x,
                        y: y0,
                        width: fill.width,
                        height: y1 - y0,
                        radius: fill.radius,
                        color: fill.color_argb,
                    });
                }
            }
        }
    }
    let units = interactions::arrange_focus_units(units, s.session.viewport().height as f32);
    let sensitive = if s.focus() {
        slices.iter().flat_map(|p| p.page.focus_color_owners()).collect()
    } else {
        Default::default()
    };
    let colored = colored_owners(units.get(active_in(s, &units)), &sensitive);
    let raster = if let Some(strip) = plan {
        let priority = fixed_pages.as_ref().map(|_| (v.height as f32, velocity < 0.));
        strip.rasterize(previous.as_ref(), &slices, s.scroll_distance, scale, priority, |y, rows| {
            if let Some(pages) = &mut fixed_pages
                && let Some(tile) = pages.band(s, &slices, width, rows, y)
            {
                return tile;
            }
            paint_band(s, &slices, transparent, width, rows, y, None)
        })
    } else {
        paint_band(s, &slices, transparent, width, height, top, colored.as_deref())
    };
    if fixed_pages.is_some() && previous.is_some() {
        refill_seconds = fixed::estimate(refill_seconds, start.elapsed().as_secs_f32());
    }
    Ok(Cache {
        fixed_pages,
        refill_seconds,
        raster,
        sensitive,
        colored,
        distance: s.scroll_distance,
        top,
        height: logical_height,
        slices,
        min, max,
        marks: None,
        units,
        regions,
        underlay_fills,
    })
}
fn paint_band(
    s: &ReaderState,
    slices: &[Slice],
    transparent: bool,
    width: u32,
    height: u32,
    top: f32,
    colored: Option<&[u64]>,
) -> Arc<MobilePage> {
    let text = s.session.style().foreground;
    let focus = colored.map(|owners| (owners, Color::from_rgba8(text.red, text.green, text.blue, 255)));
    let scale = s.session.viewport().raster_scale;
    let logical_height = height as f32 / scale;
    let mut rasterizer = anyrender_vello_cpu::VelloCpuImageRenderer::new(width, height);
    let mut pixels = Vec::new();
    rasterizer.render_to_vec(
        |scene| {
            if !transparent {
                let paper = s.session.style().background;
                scene.fill(
                    Fill::NonZero,
                    Affine::scale(f64::from(scale)),
                    Color::from_rgba8(paper.red, paper.green, paper.blue, 255),
                    None,
                    &KRect::new(
                        0.0,
                        0.0,
                        f64::from(s.session.viewport().width),
                        f64::from(logical_height),
                    ),
                );
            }
            for (index, p) in slices.iter().enumerate() {
                if p.top > top + logical_height {
                    continue;
                }
                // The background between adjacent quote fragments can cross a tile edge.
                if !transparent
                    && let Some(next) = slices.get(index + 1)
                    && next.top >= top
                    && let Some(bridge) = p.page.quote_bridge_to(&next.page)
                {
                    let bottom = p.top + extent(&p.page).1;
                    scene.fill(
                        Fill::NonZero,
                        Affine::scale(f64::from(scale)),
                        bridge.color,
                        None,
                        &KRect::new(
                            f64::from(bridge.x),
                            f64::from(bottom - top),
                            f64::from(bridge.x + bridge.width),
                            f64::from(next.top - top),
                        ),
                    );
                }
                if p.top + p.height < top {
                    continue;
                }
                scene.push_clip_layer(
                    Fill::NonZero,
                    Affine::scale(f64::from(scale)),
                    &KRect::new(
                        0.0,
                        f64::from(p.top - top),
                        f64::from(s.session.viewport().width),
                        f64::from(p.top + p.height - top),
                    ),
                );
                let transform = Affine::scale(f64::from(scale))
                    * Affine::translate((0., f64::from(p.top - top)))
                    * Affine::scale(f64::from(p.scale))
                    * Affine::translate((-f64::from(p.left), -f64::from(p.origin)));
                let clip = KRect::new(
                    f64::from(p.left),
                    f64::from(p.origin + (top - p.top).max(0.0) / p.scale),
                    f64::from(p.left + s.session.viewport().width as f32 / p.scale),
                    f64::from(p.origin + (top + logical_height - p.top).min(p.height) / p.scale),
                );
                // Long fixed canvases bypass staging but share the same decode allowance.
                p.page.paint_worker_content(scene, transform, clip, transparent, focus, |request| {
                    if !transparent && s.vertical() && s.session.book().is_fixed_canvas() {
                        resolve_image_with_budget(s, request, fixed::DECODE_BYTES)
                    } else {
                        resolve_image(s, request)
                    }
                });
                p.page.paint_worker_markers(scene, reference_ink(s), transform, focus);
                scene.pop_layer();
            }
        },
        &mut pixels,
    );
    MobilePage::new(width, height, pixels, PageInfo::default())
}
pub(crate) fn render(s: &mut ReaderState) -> Result<Arc<MobilePage>> {
    render_with_progress(s,true)
}
pub(super) fn render_with_progress(s:&mut ReaderState,persist:bool)->Result<Arc<MobilePage>> {
    render_moving(s, persist, None)
}
pub(super) fn render_moving(s: &mut ReaderState, persist: bool, motion: Option<f32>) -> Result<Arc<MobilePage>> {
    let velocity = motion.unwrap_or_default();
    if s.vertical() && s.scroll_center {
        vertical::reset(s);
    } else if s.scroll_center {
        let distance = s.scroll_distance;
        let previous = s.scroll_slices.clone();
        center(s)?;
        if let Some(slice) = previous.iter().find(|p| p.position == position(s)) {
            s.scroll_distance = distance + f64::from(s.scroll_offset + slice.top);
        } else if !previous.is_empty() {
            invalidate(s);
        }
    }
    let viewport = s.session.viewport();
    if let Some(cache) = &s.scroll_cache {
        if let Some(min) = cache.min { s.scroll_distance = s.scroll_distance.max(cache.distance + f64::from(min)); }
        if let Some(max) = cache.max { s.scroll_distance = s.scroll_distance.min(cache.distance + f64::from(max)); }
    }
    let mut previous = s.scroll_cache.take().filter(|cache| {
        let page = s.session.current_page_arc();
        let current = position(s);
        cache.slices.iter().any(|p| p.position == current && Arc::ptr_eq(&p.page, &page))
    });
    if let Some(cache) = &mut previous
        && let Some(pages) = &mut cache.fixed_pages
    {
        let delta = (s.scroll_distance - cache.distance) as f32;
        let height = viewport.height as f32;
        let runway = if velocity < 0. { delta - cache.top } else { cache.top + cache.height - delta - height };
        pages.motion(velocity, height, runway, cache.refill_seconds);
    }
    let mut cache = match previous {
        Some(cache) if cache.covers(s.scroll_distance, viewport.height as f32, velocity) => cache,
        other => build_cache(s, other.filter(|c| s.vertical() && !c.raster.tiles.is_empty()), velocity)?,
    };
    let delta = (s.scroll_distance - cache.distance) as f32;
    s.scroll_slices = cache.slices.clone();
    for p in &mut s.scroll_slices {
        p.top -= delta;
    }
    if s.vertical() { vertical::adopt(s)?; }
    s.focus_units = cache.units.clone();
    for u in &mut s.focus_units {
        shift_bounds(&mut u.bounds, delta);
        shift_bounds(&mut u.lines, delta);
        shift_bounds(&mut u.headings, delta);
        shift_bounds(u.list_bounds.as_mut_slice(), delta);
    }
    let mut regions = cache.regions.clone();
    for r in &mut regions {
        shift_bounds(&mut r.bounds, delta);
    }
    regions.retain(|r| {
        r.bounds
            .iter()
            .any(|b| b.y < viewport.height as f32 && b.y + b.height > 0.0)
    });
    // Store annotation geometry in strip coordinates. A published content
    // update (including annotation edits) refreshes it even on a raster hit.
    if persist || cache.marks.is_none() {
        let saved = s.store.annotations_for_book(&s.book_id).map_err(error)?;
        let mut marks = Vec::new();
        let mut thoughts = Vec::new();
        for slice in &cache.slices {
            for annotation in &saved {
                let out = if annotation.note.is_some() { &mut thoughts } else { &mut marks };
                out.extend(slice.page.source_rects(&annotation.ranges).into_iter().map(|r| slice.rect(r)));
            }
        }
        cache.marks = Some((marks, thoughts));
    }
    let (mut marks, mut thought_marks) = cache.marks.clone().unwrap_or_default();
    shift_bounds(&mut marks, delta);
    shift_bounds(&mut thought_marks, delta);
    let index = active(s);
    if s.focus() {
        let colored = colored_owners(s.focus_units.get(index), &cache.sensitive);
        if colored != cache.colored {
            let transparent = s.session.book().metadata.layout != rebook_publication::RenditionLayout::PrePaginated;
            cache.raster = paint_band(s, &cache.slices, transparent, cache.raster.width(),
                cache.raster.height(), cache.top, colored.as_deref());
            cache.colored = colored;
        }
    }
    s.focus_anchor = s
        .focus_units
        .get(index)
        .and_then(|u| u.ranges.first().cloned());
    // Follow the focused logical page inside the current semantic reading unit.
    if let Some(unit) = s.focus_units.get(index) {
        let candidate = s
            .scroll_slices
            .iter()
            .filter_map(|p| {
                let distance = p
                    .page
                    .source_block_bounds(&unit.ranges)
                    .iter()
                    .map(|r| {
                        ((r.y0 + r.y1) as f32 / 2.0 + p.top
                            - p.origin
                            - viewport.height as f32 / 2.0)
                            .abs()
                    })
                    .min_by(f32::total_cmp)?;
                Some((p.position, p.top, distance))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((target, top, _)) = candidate
            && target != position(s)
        {
            if s.session.set_visible_position(target).is_err() {
                s.session
                    .go_to_section(target.section_index)
                    .map_err(error)?;
                s.session.set_visible_position(target).map_err(error)?;
            }
            s.scroll_offset = -top;
        }
    }
    let mut info = finish_page_info(s, regions, marks, thought_marks, index, true, persist)?;
    info.at_scroll_end = cache.max.is_some_and(|max| delta >= max - 0.01);
    info.scroll_min = cache.min.map(|v| cache.distance + f64::from(v));
    info.scroll_max = cache.max.map(|v| cache.distance + f64::from(v));
    info.raster_top = cache.top - delta;
    if cache.fixed_pages.is_some() {
        info.scroll_preview = cache.refine_visible(s, info.raster_top, viewport.height as f32, motion.is_none());
    }
    info.raster_height = cache.height;
    info.underlay_fills = cache
        .underlay_fills
        .iter()
        .map(|f| {
            let mut shifted = f.clone();
            shifted.y -= delta;
            shifted
        })
        .collect();
    info.previous_focus = destination(s, index, false).map(|(_, t)| t);
    info.next_focus = destination(s, index, true).map(|(_, t)| t);
    cache.prepare_fixed(s);
    let page = MobilePage::retained(&cache.raster, info);
    s.scroll_cache = Some(cache);
    Ok(page)
}
pub(crate) fn turn(s: &mut ReaderState, forward: bool) -> Result<Arc<MobilePage>> {
    let index = active(s);
    if let Some((next, target)) = destination(s, index, forward) {
        s.focus_anchor = s.focus_units[next].ranges.first().cloned();
        return scroll(s, target.delta, false);
    }
    // A bounded raster may end before this unit does. Keep logical page movement
    // within the unit; only an explicit turn at its edge changes semantic units.
    if step(s, forward)? {
        invalidate(s);
        s.focus_anchor = None;
        s.scroll_center = true;
    } else {
        move_unit(s, forward, true)?;
    }
    render(s)
}

/// Horizontal focus navigation skips the whole semantic reading unit, even
/// when its next heading lives in the same XHTML spine item.
pub(crate) fn turn_unit(s: &mut ReaderState, forward: bool) -> Result<Arc<MobilePage>> {
    turn_unit_result(s,forward).map(|(page,_)|page)
}
pub(crate) fn turn_unit_result(s: &mut ReaderState, forward: bool) -> Result<(Arc<MobilePage>,bool)> {
    let moved=move_unit(s,forward,true)?;
    render(s).map(|page|(page,forward&&!moved))
}
fn move_unit(s:&mut ReaderState,forward:bool,remember:bool)->Result<bool> {
    use rebook_app_core::focus_navigation::UnitKey;
    let outgoing = remember.then(|| reflow::Anchor::capture(s)).flatten()
        .map(|anchor| (UnitKey::capture(&mut s.session), anchor));
    let result=s.session.go_to_adjacent_reading_unit(if forward {PageDirection::Next}else{PageDirection::Previous}).map_err(error)?;
    if result.outcome==rebook_reader::NavigationOutcome::Moved {
        if let Some((key, anchor)) = outgoing { s.focus_history.remember(key, anchor); }
        let target = UnitKey::capture(&mut s.session);
        if let Some(anchor) = s.focus_history.get(&target).cloned() {
            invalidate(s);
            if anchor.restore(s) { return Ok(true); }
        }
        if !forward && let Some(last)=s.session.current_reading_unit_pages().map_err(error)?.last() {
            s.session.set_visible_position(last.position).map_err(error)?;
        }
        let units=interactions::focus_units(s)?;
        s.focus_anchor=(if forward {units.first()}else{units.last()}).and_then(|u|u.ranges.first().cloned());
        s.scroll_offset=0.0;
        invalidate(s);
        s.scroll_center=true;
    }
    Ok(result.outcome==rebook_reader::NavigationOutcome::Moved)
}

/// Prepare just the adjacent unit's visible viewport. The live scroll cache,
/// source anchor and persisted progress are restored even when preparation fails.
pub(crate) fn preview_unit(s:&mut ReaderState,forward:bool)->Result<Option<Arc<MobilePage>>> {
    let viewport=s.session.viewport();
    let bytes=(viewport.width as f64*f64::from(viewport.raster_scale)).ceil()*(viewport.height as f64*f64::from(viewport.raster_scale)).ceil()*4.0;
    if bytes>12.0*1024.0*1024.0 {return Ok(None);}
    let locator=s.session.current_locator();let position=position(s);
    let scroll=(s.scroll_offset,s.scroll_distance,s.scroll_context,s.scroll_center);
    let cache=s.scroll_cache.take();let slices=std::mem::take(&mut s.scroll_slices);
    let units=std::mem::take(&mut s.focus_units);let anchor=s.focus_anchor.take();
    let result=(||{
        if !move_unit(s,forward,false)? {return Ok(None);}
        let strip=render_with_progress(s,false)?;
        let mut info=strip.info();let viewport=s.session.viewport();
        let width=strip.width();let height=(viewport.height as f32*viewport.raster_scale).ceil() as u32;
        let start=-(info.raster_top*viewport.raster_scale).round() as i64;
        let paper=s.session.style().background;
        let mut pixels=[paper.red,paper.green,paper.blue,255].repeat(width as usize*height as usize);
        let stride=width as usize*4;
        for row in 0..height as i64 {
            let source=start+row;
            if source>=0&&source<i64::from(strip.height()) {
                let from=source as usize*stride;let to=row as usize*stride;
                pixels[to..to+stride].copy_from_slice(&strip.pixels[from..from+stride]);
            }
        }
        info.raster_top=0.0;info.raster_height=viewport.height as f32;
        Ok(Some(MobilePage::new(width,height,pixels,info)))
    })();
    let restored=restore_position(s,&locator,position);
    s.scroll_cache=cache;s.scroll_slices=slices;s.focus_units=units;s.focus_anchor=anchor;
    (s.scroll_offset,s.scroll_distance,s.scroll_context,s.scroll_center)=scroll;
    restored?;result
}

fn scroll(s: &mut ReaderState, delta: f32, follow_center: bool) -> Result<Arc<MobilePage>> {
    if !delta.is_finite() {
        return Err(error("滚动距离无效"));
    }
    let start_offset = s.scroll_offset;
    let mut travel = 0.0;
    s.scroll_offset += delta.clamp(
        -4.0 * s.session.viewport().height as f32,
        4.0 * s.session.viewport().height as f32,
    );
    for _ in 0..8 {
        let (_, height) = current_extent(s);
        if s.scroll_offset >= height {
            if !step(s, true)? {
                s.scroll_offset = s.scroll_offset.min(height - s.session.viewport().height as f32 / 2.0);
                break;
            }
            let advance = height + s.session.current_page().leading_gap();
            s.scroll_offset -= advance;
            travel += advance;
        } else if s.scroll_offset < -(s.session.viewport().height as f32) / 2.0 {
            let gap = s.session.current_page().leading_gap();
            if !step(s, false)? {
                s.scroll_offset = s
                    .scroll_offset
                    .max(-(s.session.viewport().height as f32) / 2.0);
                break;
            }
            let advance = current_extent(s).1 + gap;
            s.scroll_offset += advance;
            travel -= advance;
        } else {
            break;
        }
    }
    s.scroll_distance += f64::from(travel + s.scroll_offset - start_offset);
    if follow_center {
        s.focus_anchor = None;
    }
    render(s)
}
impl MobileReader {
    fn apply_scroll(self: &Arc<Self>, s: &mut ReaderState, delta: f32, velocity: f32) -> Result<Arc<MobilePage>> {
        s.store.wake().allow_progress(&s.book_id);
        // A small drag within the same passages must not regenerate just-deleted content.
        let before = s.auto_paused.then(|| vertical::visible_demand(s));
        let page = if s.vertical() {
            let page = vertical::advance(s, delta, false, Some(velocity))?;
            vertical::defer_save(self, s);
            Ok(page)
        } else if s.focus() { scroll(s, delta, true) } else { render(s) }?;
        if let Some(previous) = before {
            s.auto_paused = !vertical::visible_demand(s).iter().any(|(index, ranges)| {
                ranges.iter().any(|range| !rebook_app_core::reading_ai::relevant(
                    *index, std::slice::from_ref(range), &previous,
                ))
            });
        }
        Ok(page)
    }
}
#[uniffi::export]
impl MobileReader {
    pub async fn scroll_by(self: Arc<Self>, delta: f32) -> Result<Arc<MobilePage>> {
        work(move || self.with(|s| self.apply_scroll(s, delta, 0.))).await
    }

    // Requests can supersede one another while rendering. Absolute positions
    // keep the latest request accurate even when intermediate events are skipped.
    pub async fn scroll_to(
        self: Arc<Self>,
        context: u64,
        target: f64,
        velocity: f32,
    ) -> Result<Option<Arc<MobilePage>>> {
        work(move || self.with(|s| {
            if !s.vertical() || s.scroll_context != context {
                return Ok(None);
            }
            let delta = (target - s.scroll_distance) as f32;
            if delta == 0. && velocity == 0. && s.session.book().is_fixed_canvas() {
                // Sharpening the same position is not a new progress event.
                return render_with_progress(s, false).map(Some);
            }
            self.apply_scroll(s, delta, velocity).map(Some)
        })).await
    }
    pub async fn selection(self: Arc<Self>) -> Result<Option<SelectedText>> {
        work(move || self.with(|s| selected(s))).await
    }
    pub async fn begin_selection_handle(self: Arc<Self>, start: bool) -> Result<()> {
        work(move || {
            self.with(|s| {
                s.selection_drag_anchor = if start {
                    s.selection_end.clone()
                } else {
                    s.selection_start.clone()
                };
                Ok(())
            })
        })
        .await
    }
    pub async fn extend_selection(self: Arc<Self>, x: f32, y: f32) -> Result<Option<SelectedText>> {
        work(move || {
            self.with(|s| {
                if !x.is_finite() || !y.is_finite() {
                    return Err(error("选择坐标无效"));
                }
                let Some(anchor) = s.selection_drag_anchor.clone() else {
                    return Ok(None);
                };
                let Some(focus) = hit(s, x, y, false)? else {
                    return selected(s);
                };
                s.selected = s
                    .session
                    .selection_between_with_granularity(&anchor, &focus, s.selection_mode)
                    .map_err(error)?;
                if anchor.ordering_key() <= focus.ordering_key() {
                    s.selection_start = Some(anchor);
                    s.selection_end = Some(focus);
                } else {
                    s.selection_start = Some(focus);
                    s.selection_end = Some(anchor);
                }
                selected(s)
            })
        })
        .await
    }
}
