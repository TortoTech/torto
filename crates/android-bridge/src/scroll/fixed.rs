//! A fixed canvas often spans several strip tiles. Composite at display
//! resolution (or half resolution when a fling outruns the strip) and copy
//! the intersecting rows without changing layout or the physical tile grid.
use super::*;
use std::sync::Weak;

// Charge both the leading page and speculative pages to the
// existing mobile raster allowance. Long canvases use regular tile painting.
const PAGE_BYTES: usize = 8 * 1024 * 1024;
const LOOKAHEAD: usize = 2;
pub(super) const DECODE_BYTES: usize = MOBILE_RASTER_BUDGET - (1 + LOOKAHEAD) * PAGE_BYTES;

#[derive(Clone, Copy, PartialEq)]
struct Canvas {
    width: u32,
    rows: u32,
    scale: f32,
    paper: [u8; 4],
}

impl Canvas {
    fn new(s: &ReaderState, p: &Slice, width: u32) -> Option<Self> {
        let scale = s.session.viewport().raster_scale;
        let rows = (p.height * scale).round() as u32;
        let bg = s.session.style().background;
        if rows == 0 || rows > 16384 || u64::from(width) * u64::from(rows) > (PAGE_BYTES / 4) as u64
        {
            return None;
        }
        Some(Self {
            width,
            rows,
            scale,
            paper: [bg.red, bg.green, bg.blue, 255],
        })
    }

    fn preview(self) -> Self {
        Self {
            width: self.width.div_ceil(2),
            rows: self.rows.div_ceil(2),
            scale: self.scale * 0.5,
            ..self
        }
    }

    fn draw(
        self,
        p: &Slice,
        ink: Color,
        resolve: impl FnMut(&rebook_layout::DeferredRaster) -> Option<rebook_layout::RasterImage>,
    ) -> Vec<u8> {
        let mut pixels = Vec::new();
        let transform = Affine::scale(f64::from(self.scale) * f64::from(p.scale))
            * Affine::translate((-f64::from(p.left), -f64::from(p.origin)));
        let clip = transform.inverse().transform_rect_bbox(KRect::new(
            0.,
            0.,
            self.width.into(),
            self.rows.into(),
        ));
        let mut painter = anyrender_vello_cpu::VelloCpuImageRenderer::new(self.width, self.rows);
        painter.render_to_vec(
            |scene| {
                let [r, g, b, _] = self.paper;
                scene.fill(
                    Fill::NonZero,
                    Affine::IDENTITY,
                    Color::from_rgba8(r, g, b, 255),
                    None,
                    &KRect::new(0., 0., self.width.into(), self.rows.into()),
                );
                p.page
                    .paint_worker_content(scene, transform, clip, false, None, resolve);
                p.page.paint_worker_markers(scene, ink, transform, None);
            },
            &mut pixels,
        );
        pixels
    }
}

struct Page {
    // Pin the predicted layout until consumption. Otherwise installing the
    // second layout can evict the first one and trigger endless re-prefetch.
    layout: Arc<PageDisplayList>,
    canvas: Canvas,
    pixels: Arc<OnceLock<Option<Vec<u8>>>>,
}

impl Page {
    fn new(p: &Slice, canvas: Canvas) -> Self {
        Self {
            layout: Arc::clone(&p.page),
            canvas,
            pixels: Default::default(),
        }
    }
    fn matches(&self, p: &Slice, canvas: Canvas) -> bool {
        self.canvas == canvas && Arc::ptr_eq(&self.layout, &p.page)
    }
}

#[derive(Default)]
pub(super) struct Pages {
    current: Option<Page>,
    ahead: Vec<Page>,
    preview: bool,
    backward: bool,
    edge: Option<Weak<PageDisplayList>>,
}

pub(super) enum Preparation {
    Layout,
    Paint { width: u32 },
}

impl Pages {
    // Called before consuming predictions. A reversal must not queue another
    // old-direction render or leave its speculative work ahead of the viewport.
    pub fn motion(&mut self, velocity: f32, viewport: f32, runway: f32, refill: f32) {
        let backward = if velocity == 0. {
            self.backward
        } else {
            velocity < 0.
        };
        let moving = velocity.abs() > viewport;
        // Keep preview work stable across a refill, until deceleration gives
        // full-quality painting enough time again.
        let travel = velocity.abs() * refill;
        let preview = moving
            && (travel >= runway.max(viewport * 0.2)
                || (self.preview && backward == self.backward && travel >= viewport * 0.2));
        if self.backward != backward {
            self.ahead.clear();
            self.edge = None;
        }
        self.backward = backward;
        self.preview = preview;
    }

    // This path runs on the native render worker, never on the UI thread.
    pub fn band(
        &mut self,
        s: &ReaderState,
        slices: &[Slice],
        width: u32,
        rows: u32,
        top: f32,
    ) -> Option<Arc<MobilePage>> {
        let scale = s.session.viewport().raster_scale;
        let stride = width as usize * 4;

        let mut preview = false;
        let paper = s.session.style().background;
        let mut pixels =
            [paper.red, paper.green, paper.blue, 255].repeat(width as usize * rows as usize);
        for i in 0..slices.len() {
            // Keep the leading partial page for the next strip extension.
            let p = &slices[if self.backward {
                slices.len() - 1 - i
            } else {
                i
            }];
            let start = ((p.top - top) * scale).round() as i64;
            if start >= rows as i64 || start.saturating_add((p.height * scale).round() as i64) <= 0
            {
                continue;
            }
            let canvas = Canvas::new(s, p, width)?;
            let small = canvas.preview();
            // Join an in-flight full paint through its OnceLock. If the task
            // hasn't started, this worker can fill the same slot immediately.
            let usable =
                |page: &Page| page.matches(p, canvas) || (self.preview && page.matches(p, small));
            if !self.current.as_ref().is_some_and(usable) {
                self.current = Some(match self.ahead.iter().position(usable) {
                    Some(index) => self.ahead.remove(index),
                    None => Page::new(p, if self.preview { small } else { canvas }),
                });
            }
            let current = self.current.as_ref().unwrap();
            let slot = &current.pixels;
            let drawing = current.canvas;
            let page = slot
                .get_or_init(|| {
                    Some(drawing.draw(p, reference_ink(s), |r| {
                        if drawing == canvas {
                            resolve_image_with_budget(s, r, DECODE_BYTES)
                        } else {
                            resolve_image_with(s, r, || {
                                r.load_preview_for_paint(s.source.as_ref(), DECODE_BYTES)
                            })
                        }
                    }))
                })
                .as_ref()?;
            let src = (-start).max(0) as usize * stride;
            let dst = start.max(0) as usize * stride;
            let count = (pixels.len() - dst).min(canvas.rows as usize * stride - src);
            if drawing == canvas {
                pixels[dst..dst + count].copy_from_slice(&page[src..src + count]);
            } else {
                preview = true;
                expand_rows(page, src / stride, &mut pixels[dst..dst + count], stride);
            }
        }
        Some(MobilePage::new(
            width,
            rows,
            pixels,
            PageInfo {
                scroll_preview: preview,
                ..Default::default()
            },
        ))
    }

    // Ask the session's existing generation-aware worker for the next layout.
    // Completion wakes the current strip; no timers or polling while idle.
    pub(super) fn prepare(
        &mut self,
        s: &mut ReaderState,
        slices: &[Slice],
        top: f32,
        phase: Preparation,
    ) {
        let (edge, dir) = if self.backward {
            (
                slices.iter().find(|p| p.top + p.height > top),
                PageDirection::Previous,
            )
        } else {
            (slices.last(), PageDirection::Next)
        };
        let Some(edge) = edge else { return };
        let key = Arc::downgrade(&edge.page);
        if self.edge.as_ref().is_some_and(|old| old.ptr_eq(&key)) {
            return;
        }
        let mut position = edge.position;
        // First overlap layout with the current strip. Keep the old slots
        // available until band() has consumed every newly visible page.
        let mut old = match phase {
            Preparation::Layout => Vec::new(),
            Preparation::Paint { .. } => std::mem::take(&mut self.ahead),
        };
        // Maintain the same bounded runway through brief pauses between flings.
        for _ in 0..LOOKAHEAD {
            let owner = s.owner.clone();
            let result = s
                .session
                .try_scroll_neighbor(position, dir, move || wake(owner.clone()));
            let mut entries = match result {
                Ok(rebook_reader::ScrollNeighbor::Pending) => return,
                Ok(rebook_reader::ScrollNeighbor::Ready(entries)) => entries,
                _ => break,
            };
            let entry = if self.backward {
                entries.pop()
            } else {
                entries.into_iter().next()
            };
            let Some(entry) = entry else { break };
            position = entry.position;
            let Preparation::Paint { width } = phase else {
                continue;
            };
            let p = Slice::continuous(s, entry);
            let Some(canvas) = Canvas::new(s, &p, width) else {
                break;
            };
            // Always keep a head start on sharp pages. A brief spike in speed
            // must not throw away a nearly complete full-resolution render.
            let page = if let Some(index) = old.iter().position(|page| page.matches(&p, canvas)) {
                old.remove(index)
            } else {
                Self::schedule(s, p, canvas)
            };
            self.ahead.push(page);
        }
        if matches!(phase, Preparation::Paint { .. }) {
            self.edge = Some(key);
        }
    }

    fn schedule(s: &ReaderState, p: Slice, canvas: Canvas) -> Page {
        let page = Page::new(&p, canvas);
        let slot = Arc::downgrade(&page.pixels);
        let source = s.source.clone();
        let ink = reference_ink(s);
        let ticket = reading_cache::current();
        runtime().spawn_blocking(move || {
            let draw = || {
                let Some(pixels) = slot.upgrade() else { return };
                if reading_cache::check().is_err() {
                    return;
                }
                pixels.get_or_init(|| {
                    // An abandoned or failed speculative frame must never be
                    // published with missing images. Normal paint can retry.
                    let mut complete = true;
                    let frame = canvas.draw(&p, ink, |r| {
                        if !complete
                            || Arc::strong_count(&pixels) < 2
                            || reading_cache::check().is_err()
                        {
                            complete = false;
                            return None;
                        }
                        let image = r
                            .load_for_paint(source.as_ref(), DECODE_BYTES)
                            .ok()
                            .flatten();
                        complete = image.is_some();
                        image
                    });
                    (complete && reading_cache::check().is_ok()).then_some(frame)
                });
            };
            if let Some(t) = ticket {
                t.sync(draw)
            } else {
                draw()
            }
        });
        page
    }
}

impl Cache {
    // A slow or stationary request may hit the same cached strip. Replace only
    // visible previews, preserving geometry and every unchanged tile handle.
    pub(super) fn refine_visible(
        &mut self,
        s: &ReaderState,
        top: f32,
        height: f32,
        settled: bool,
    ) -> bool {
        let Some(pages) = &mut self.fixed_pages else {
            return false;
        };
        let rows = self.raster.height();
        let span = rows as f32 / s.session.viewport().raster_scale;
        let mut changed = None;
        let tiles = &self.raster.tiles;
        for index in 0..tiles.len() {
            let i = if pages.backward {
                tiles.len() - index - 1
            } else {
                index
            };
            let tile = &tiles[i];
            let y = top + i as f32 * span;
            if !tile.scroll_preview() || y + span <= 0. || y >= height {
                continue;
            }
            if !settled {
                return true;
            }
            let band_top = self.top + i as f32 * span;
            let width = tile.width();
            let sharp = pages
                .band(s, &self.slices, width, rows, band_top)
                .unwrap_or_else(|| paint_band(s, &self.slices, false, width, rows, band_top, None));
            changed.get_or_insert_with(|| self.raster.tiles.clone())[i] = sharp;
        }
        if let Some(tiles) = changed {
            self.raster = MobilePage::tiled(tiles);
        }
        false
    }
}

// Expand only intersecting rows. Coordinates are relative to the original page,
// so adjacent tiles agree even at odd boundaries and on odd-width displays.
fn expand_rows(source: &[u8], first: usize, output: &mut [u8], stride: usize) {
    let small_stride = (stride / 4).div_ceil(2) * 4;
    for (i, row) in output.chunks_exact_mut(stride).enumerate() {
        let offset = (first + i) / 2 * small_stride;
        let src = &source[offset..offset + small_stride];
        for (pixel, pair) in src.chunks_exact(4).zip(row.chunks_mut(8)) {
            pair[..4].copy_from_slice(pixel);
            if pair.len() == 8 {
                pair[4..].copy_from_slice(pixel);
            }
        }
    }
}

fn wake(owner: Weak<MobileReader>) {
    // Never take the session lock on the layout worker. A foreground
    // render may already hold it while waiting for this very layout.
    runtime().spawn_blocking(move || {
        let Some(reader) = owner.upgrade() else {
            return;
        };
        let _ = reader.with(|s| {
            if s.vertical()
                && let Some(mut cache) = s.scroll_cache.take()
            {
                cache.prepare_fixed(s);
                s.scroll_cache = Some(cache);
            }
            Ok(())
        });
    });
}

// Track slow refills quickly and decay gradually. Reserve one request and
// one display frame for coalescing, copying and uploading the next bitmap.
pub(super) fn estimate(previous: f32, sample: f32) -> f32 {
    let sample = (sample + 0.040).clamp(0.065, 0.240);
    sample.max(previous * 0.8 + sample * 0.2)
}

pub(super) fn lead(speed: f32, seconds: f32, margin: f32) -> f32 {
    (speed * seconds).clamp(-0.72 * margin, 0.72 * margin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_requires_pressure_and_resets_on_slowdown_or_reverse() {
        let mut pages = Pages::default();
        pages.motion(3000., 800., 600., 0.1);
        assert!(!pages.preview);
        pages.motion(3000., 800., 210., 0.1);
        assert!(pages.preview);
        pages.motion(3000., 800., 600., 0.1);
        assert!(pages.preview);
        pages.motion(-3000., 800., 600., 0.1);
        assert!(!pages.preview && pages.backward);
        pages.motion(-3000., 800., 0., 0.1);
        assert!(pages.preview);
        pages.motion(-750., 800., 0., 0.24);
        assert!(!pages.preview);
        pages.motion(0., 800., 0., 0.24);
        assert!(!pages.preview && pages.backward);
    }

    #[test]
    fn odd_sized_preview_keeps_pixel_alignment_across_bands() {
        let pixels: Vec<u8> = (0u8..9).flat_map(|p| [p; 4]).collect();
        let mut full = vec![0; 5 * 5 * 4];
        let (a, b) = full.split_at_mut(3 * 5 * 4);
        expand_rows(&pixels, 0, a, 20);
        expand_rows(&pixels, 3, b, 20);
        for (i, pixel) in full.chunks_exact(4).enumerate() {
            assert_eq!(pixel, &[(i / 5 / 2 * 3 + i % 5 / 2) as u8; 4]);
        }
    }

    #[test]
    fn slow_refill_extends_prediction_but_leaves_room_to_reverse() {
        let slow = estimate(0.085, 0.14);
        assert!(slow > 0.17);
        let fast = estimate(slow, 0.001);
        assert!(fast < slow && fast > 0.1);
        assert_eq!(lead(0., slow, 500.), 0.);
        assert_eq!(lead(5000., slow, 500.), 360.);
        assert_eq!(lead(-5000., slow, 500.), -360.);
        assert_eq!(estimate(slow, 10.), 0.24);
    }
}
