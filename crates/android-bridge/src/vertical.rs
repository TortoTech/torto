//! Continuous mobile reading. Layout and rasterization run on a native worker.
//! The live cursor is adopted from pinned pages only after positioning the strip.
use crate::*;
use rebook_publication::RenditionLayout;
use rebook_reader::ReaderSectionPage;
use scroll::Slice;
use std::time::{Duration, Instant};

fn fixed(s: &ReaderState) -> bool {
    s.session.book().metadata.layout == RenditionLayout::PrePaginated
}

impl Slice {
    pub(super) fn continuous(s: &ReaderState, entry: ReaderSectionPage) -> Self {
        let page = entry.page;
        let paper = fixed(s)
            .then(|| {
                page.authored_paper()
                    .map(|p| p.0)
                    .or_else(|| page.image_bounds())
            })
            .flatten()
            .filter(|r| r.width() > 0. && r.height() > 0.);
        let (left, origin, scale, height) = if let Some(rect) = paper {
            let scale = s.session.viewport().width as f32 / rect.width() as f32;
            (
                rect.x0 as f32,
                rect.y0 as f32,
                scale,
                rect.height() as f32 * scale,
            )
        } else {
            let y = page.content_top().unwrap_or(0.);
            (
                0.,
                y,
                1.,
                (page.content_bottom().unwrap_or(page.height() as f32) - y).max(1.),
            )
        };
        Self {
            position: entry.position,
            page,
            left,
            origin,
            scale,
            height,
            top: 0.,
        }
    }
    pub(super) fn entry(&self) -> ReaderSectionPage {
        ReaderSectionPage {
            position: self.position,
            page: self.page.clone(),
            placeholder: false,
            visible_top: None,
            visible_bottom: None,
        }
    }
    pub(super) fn rect(&self, r: kurbo::Rect) -> Rect {
        Rect {
            x: (r.x0 as f32 - self.left) * self.scale,
            y: (r.y0 as f32 - self.origin) * self.scale + self.top,
            width: r.width() as f32 * self.scale,
            height: r.height() as f32 * self.scale,
        }
    }
    fn gap(&self, next: &Slice, fixed: bool) -> f32 {
        if fixed {
            8.
        } else if self.position.section_index != next.position.section_index {
            next.page.leading_gap().max(24.)
        } else {
            next.page.leading_gap()
        }
    }
}
fn current(s: &ReaderState) -> Slice {
    Slice::continuous(
        s,
        ReaderSectionPage {
            position: scroll::position(s),
            page: s.session.current_page_arc(),
            placeholder: false,
            visible_top: None,
            visible_bottom: None,
        },
    )
}

pub(super) struct Window {
    pub slices: Vec<Slice>,
    pub min: Option<f32>,
    pub max: Option<f32>,
}

pub(super) fn window(s: &mut ReaderState, lower: f32, upper: f32) -> Result<Window> {
    let h = s.session.viewport().height as f32;
    let mut first = current(s);
    first.top = -s.scroll_offset;
    let mut slices = std::collections::VecDeque::from([first]);
    let mut start = false;
    let mut end = false;
    // Neighbour pages are pinned while composing the strip. Include enough
    // preceding content to fill the last viewport even after jumping to EOF.
    let mut low = lower.min(-h);
    for _ in 0..2 {
        while slices[0].top >= low && !start {
            let edge = &slices[0];
            let Some(entry) = s
                .session
                .scroll_page_on_worker(edge.position, PageDirection::Previous)
                .map_err(error)?
            else {
                start = true;
                break;
            };
            let mut page = Slice::continuous(s, entry);
            page.top = edge.top - page.height - page.gap(edge, fixed(s));
            slices.push_front(page);
        }
        let top = if start { slices[0].top.max(0.) } else { 0. };
        while !end {
            let edge = slices.back().unwrap();
            if edge.top + edge.height > upper + top {
                break;
            }
            let Some(entry) = s
                .session
                .scroll_page_on_worker(edge.position, PageDirection::Next)
                .map_err(error)?
            else {
                end = true;
                break;
            };
            let mut page = Slice::continuous(s, entry);
            page.top = edge.top + edge.height + edge.gap(&page, fixed(s));
            slices.push_back(page);
        }
        let edge = slices.back().unwrap();
        if !end || edge.top + edge.height >= h {
            break;
        }
        low = lower + edge.top + edge.height - h;
    }
    let edge = slices.back().unwrap();
    let min = start.then_some(slices[0].top);
    let max = end.then_some((edge.top + edge.height - h).max(min.unwrap_or(f32::NEG_INFINITY)));
    let shift = 0f32
        .max(min.unwrap_or(f32::NEG_INFINITY))
        .min(max.unwrap_or(f32::INFINITY));
    s.scroll_distance += f64::from(shift);
    for p in &mut slices {
        p.top -= shift;
    }
    Ok(Window {
        slices: slices.into(),
        min: min.map(|x| x - shift),
        max: max.map(|x| x - shift),
    })
}

pub(super) fn adopt(s: &mut ReaderState) -> Result<()> {
    let page = s
        .scroll_slices
        .iter()
        .find(|p| p.top + p.height > 0.)
        .ok_or_else(|| error("Missing scroll page"))?;
    if scroll::position(s) != page.position {
        s.session
            .set_scroll_position(&page.entry())
            .map_err(error)?;
    }
    s.scroll_offset = -page.top;
    Ok(())
}

// The viewport can straddle multiple spine items. Each AI batch must
// resolve against the section that owns its visible source ranges.
pub(super) fn visible_demand(s: &ReaderState) -> rebook_app_core::reading_ai::Demand {
    let h = s.session.viewport().height as f32;
    let mut demand = rebook_app_core::reading_ai::Demand::new();
    for slice in &s.scroll_slices {
        if slice.top >= h || slice.top + slice.height <= 0. {
            continue;
        }
        let index = slice.position.section_index;
        if demand.last().is_none_or(|(i, _)| *i != index) {
            demand.push((index, Vec::new()));
        }
        let ranges = &mut demand.last_mut().unwrap().1;
        for r in slice
            .page
            .content_sources()
            .into_iter()
            .chain(slice.page.geometry_sources().cloned())
        {
            if slice
                .page
                .source_block_bounds(std::slice::from_ref(&r))
                .into_iter()
                .any(|b| {
                    let rect = slice.rect(b);
                    rect.y < h && rect.y + rect.height > 0.
                })
                && !ranges.contains(&r)
            {
                ranges.push(r);
            }
        }
    }
    demand.retain(|(_, ranges)| !ranges.is_empty());
    demand
}

pub(super) fn fraction(s: &ReaderState) -> Option<f32> {
    let page = s
        .scroll_slices
        .iter()
        .find(|p| p.position == scroll::position(s))?;
    Some((-page.top / page.height).clamp(0., 1.))
}

pub(super) fn locate(s: &ReaderState, locator: &mut rebook_publication::LocatorV1) {
    if fixed(s) {
        if let Some(v) = fraction(s) {
            locator.progression = Some(v.into());
        }
    } else if let Some(source) = leading(s) {
        locator.source = Some(source);
    }
}

fn leading(s: &ReaderState) -> Option<SourceRange> {
    let slice = s
        .scroll_slices
        .iter()
        .find(|p| p.position == scroll::position(s))?;
    let page = &slice.page;
    let hit = page.hit_test_text(0., slice.origin - slice.top + 1., false)?;
    page.text_region_source_range(hit.region_index, hit.cluster_start..hit.cluster_end)
}

pub(super) fn reset(s: &mut ReaderState) {
    let page = current(s);
    s.scroll_offset = if fixed(s) {
        page.height
            * s.fixed_offset
                .take()
                .filter(|(section, _)| *section == page.position.section_index)
                .map_or(0., |(_, y)| y.clamp(0., 1.))
    } else {
        s.focus_anchor
            .as_ref()
            .and_then(|r| page.page.source_content_bounds(std::slice::from_ref(r)))
            .map_or(0., |r| (r.y0 as f32 - page.origin).max(0.))
    };
    s.scroll_center = false;
}

pub(super) struct Anchor {
    source: Option<SourceRange>,
    offset: f32,
    fraction: f32,
}
impl Anchor {
    pub fn capture(s: &ReaderState) -> Option<Self> {
        if !s.vertical() || s.scroll_slices.is_empty() {
            return None;
        }
        let source = (!fixed(s)).then(|| leading(s)).flatten();
        let offset = source
            .as_ref()
            .and_then(|r| s.session.current_page().source_text_baseline(r))
            .map_or(0., |y| y - current(s).origin - s.scroll_offset);
        Some(Self {
            source,
            offset,
            fraction: fraction(s).unwrap_or(0.),
        })
    }
    pub fn restore(self, s: &mut ReaderState) {
        let y = self.source.and_then(|r| {
            s.session.go_to_source(&r.start).ok()?;
            s.session.current_page().source_text_baseline(&r)
        });
        let page = current(s);
        s.scroll_offset = y.map_or(page.height * self.fraction, |y| {
            y - page.origin - self.offset
        });
        s.scroll_center = false;
    }
}

pub(super) fn advance(s: &mut ReaderState, delta: f32, persist: bool, velocity: Option<f32>) -> Result<Arc<MobilePage>> {
    if !delta.is_finite() || velocity.is_some_and(|v| !v.is_finite()) {
        return Err(error("Invalid scroll distance"));
    }
    let limit = 2. * s.session.viewport().height as f32;
    let delta = delta.clamp(-limit, limit);
    s.scroll_distance += f64::from(delta);
    s.scroll_offset += delta;
    // The last drag event and the start of the next fling may both report zero
    // velocity. Only a stationary request should block on sharpening old tiles.
    scroll::render_moving(s, persist, velocity)
}

pub(super) fn flush(s: &mut ReaderState) -> Result<()> {
    if s.pending_save.take().is_some() {
        s.store
            .save_progress(&s.book_id, &sync_locator(s, 0, true))
            .map_err(error)?;
    }
    Ok(())
}

// One sleeping job per burst, no per-frame writes or timers after settling.
pub(super) fn defer_save(reader: &Arc<MobileReader>, s: &mut ReaderState) {
    let delay = Duration::from_millis(300);
    if s.pending_save.replace(Instant::now() + delay).is_some() {
        return;
    }
    let weak = Arc::downgrade(reader);
    runtime().spawn(async move {
        let mut wait = delay;
        loop {
            tokio::time::sleep(wait).await;
            let Some(reader) = weak.upgrade() else { return };
            let result = work(move || {
                reader.with(|s| {
                    if let Some(deadline) = s.pending_save {
                        if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                            return Ok(Some(remaining));
                        }
                        flush(s)?;
                    }
                    Ok(None)
                })
            })
            .await;
            match result {
                Ok(Some(remaining)) => wait = remaining,
                _ => return,
            }
        }
    });
}
