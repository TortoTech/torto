//! Fixed physical rows keep adjacent rasters on the same pixel grid. The
//! viewport moves continuously; only the leading/trailing tiles change.
use super::{Cache, MobilePage, Slice};
use std::sync::Arc;

pub(super) struct Strip {
    pub height: u32,
    pub rows: u32,
    pub top: f32,
    pub shift: i32,
}

impl Strip {
    pub fn plan(
        height: u32,
        viewport: u32,
        scale: f32,
        distance: f64,
        old: Option<&Cache>,
    ) -> Self {
        // Roughly 3 MiB per tile at the normal 24 MiB strip budget. Keep a
        // full viewport even when a very large display leaves little overscan.
        let rows = (height / 8).min(height.saturating_sub(viewport) / 4);
        let rows = if rows < 64 { height } else { rows };
        let height = height / rows * rows;
        let center = -((height - viewport) as f32 * 0.5).floor() / scale;
        let mut plan = Self {
            height,
            rows,
            top: center,
            shift: 0,
        };
        if let Some(old) =
            old.filter(|c| c.raster.tiles.first().is_some_and(|t| t.height() == rows))
        {
            let old_top = old.top - (distance - old.distance) as f32;
            let shift = ((center - old_top) * scale / rows as f32).round() as i32;
            let top = old_top + shift as f32 * rows as f32 / scale;
            if top <= 0. && top + height as f32 / scale >= viewport as f32 / scale {
                plan.top = top;
                plan.shift = shift;
            }
        }
        plan
    }

    // Move whole rows only: the surrounding strip keeps its pixel grid and
    // a reversal always has at least a tile of runway on the trailing side.
    pub fn bias(&mut self, viewport: u32, scale: f32, velocity: f32, seconds: f32) {
        let margin = self.height.saturating_sub(viewport) as f32 * 0.5;
        let travel = super::fixed::lead(velocity * scale, seconds, margin);
        let available = if travel > 0. {
            -self.top * scale
        } else {
            self.top * scale + 2. * margin
        };
        if travel.abs() >= self.rows as f32 * 0.5 && available >= 2. * self.rows as f32 {
            let step = if travel > 0. { 1 } else { -1 };
            self.shift += step;
            self.top += step as f32 * self.rows as f32 / scale;
        }
    }

    pub fn rasterize(
        &self,
        previous: Option<&Cache>,
        slices: &[Slice],
        distance: f64,
        scale: f32,
        priority: Option<(f32, bool)>,
        mut paint: impl FnMut(f32, u32) -> Arc<MobilePage>,
    ) -> Arc<MobilePage> {
        let count = self.height / self.rows;
        if count == 1 {
            return paint(self.top, self.height);
        }
        let span = self.rows as f32 / scale;
        let mut tiles = vec![None; count as usize];
        let mut missing = Vec::new();
        for row in 0..count {
            let top = self.top + row as f32 * span;
            let cached = previous.and_then(|old| {
                let index = usize::try_from(row as i32 + self.shift).ok()?;
                let tile = old.raster.tiles.get(index)?;
                let delta = (distance - old.distance) as f32;
                let expected = old.top + index as f32 * span - delta;
                if tile.height() != self.rows || (expected - top).abs() * scale > 0.01 {
                    return None;
                }
                // Never carry text across a relayout or a changed page boundary.
                let mut prior = old.slices.iter().filter(|p| overlaps(p, top + delta, span));
                for page in slices.iter().filter(|p| overlaps(p, top, span)) {
                    let before = prior.next()?;
                    if !Arc::ptr_eq(&before.page, &page.page)
                        || before.position != page.position
                        || (before.top - delta - page.top).abs() * scale > 0.05
                    {
                        return None;
                    }
                }
                prior.next().is_none().then(|| Arc::clone(tile))
            });
            if let Some(tile) = cached {
                tiles[row as usize] = Some(tile);
            } else {
                missing.push((row, top));
            }
        }
        if let Some((viewport, backward)) = priority {
            missing.sort_by_key(|&(row, top)| priority_key(row, top, span, viewport, backward));
        }
        for (row, top) in missing {
            tiles[row as usize] = Some(paint(top, self.rows));
        }
        MobilePage::tiled(tiles.into_iter().map(Option::unwrap).collect())
    }
}

// Paint visible tiles, then the leading edge, then any remaining trailing
// tiles. Keep display order independent from work order, including reversals.
fn priority_key(row: u32, top: f32, span: f32, viewport: f32, backward: bool) -> (u8, u32) {
    let above = top + span <= 0.;
    let below = top >= viewport;
    let rank = if !above && !below {
        0
    } else if above == backward {
        1
    } else {
        2
    };
    let reverse = if rank == 2 { !backward } else { backward };
    (rank, if reverse { u32::MAX - row } else { row })
}

fn overlaps(page: &Slice, top: f32, span: f32) -> bool {
    page.top < top + span && page.top + page.height > top
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_rows_precede_leading_then_trailing_rows_on_reversal() {
        for (backward, expected) in [(false, [2, 3, 4, 5, 1, 0]), (true, [3, 2, 1, 0, 4, 5])] {
            let mut rows = [0, 1, 2, 3, 4, 5];
            rows.sort_by_key(|&i| priority_key(i, i as f32 * 100. - 200., 100., 200., backward));
            assert_eq!(rows, expected);
        }
    }

    #[test]
    fn direction_bias_reuses_whole_rows_and_never_exposes_the_paper_edge() {
        for (available, viewport) in [(5824, 2209), (900, 760), (2400, 2400)] {
            for speed in [-5000., 0., 5000.] {
                let scale = 2.625;
                let mut strip = Strip::plan(available, viewport, scale, 0., None);
                let before = strip.top;
                strip.bias(viewport, scale, speed, 0.16);
                assert!(strip.top <= 0.);
                assert!(strip.top * scale + strip.height as f32 >= viewport as f32);
                let delta = ((strip.top - before) * scale).round() as i32;
                assert_eq!(delta, strip.shift * strip.rows as i32);
                if available == 5824 && speed != 0. {
                    assert_eq!(strip.shift, if speed > 0. { 1 } else { -1 });
                } else if speed == 0. || available == viewport {
                    assert_eq!(strip.shift, 0);
                }
            }
        }
    }

    #[test]
    fn physical_rows_cover_the_viewport_without_growing_the_budget() {
        for (available, viewport, scale) in [
            (5830, 2400, 2.625),
            (1920, 640, 1.),
            (4380, 3900, 3.5),
            (3302, 3300, 3.),
            (4200, 4200, 4.),
        ] {
            let plan = Strip::plan(available, viewport, scale, 0., None);
            assert!(plan.height <= available);
            assert_eq!(plan.height % plan.rows, 0);
            assert!(plan.top <= 0.);
            let bottom = plan.top * scale + plan.height as f32;
            assert!(bottom >= viewport as f32);
            assert!((plan.top * scale - (plan.top * scale).round()).abs() < 0.001);
        }
    }
}
