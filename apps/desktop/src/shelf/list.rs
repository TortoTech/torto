//! A single virtual column sharing the shelf's input and selection handling.
use super::*;
use crate::ui::interface_size;
use egui::{FontId, Rect, Response, Stroke, StrokeKind, Ui, pos2, vec2};
use rebook_formats::BookFormat;
use std::path::PathBuf;

// Extend only the list's hit area into the page margin. Keep the cover and columns fixed.
pub(super) const CHECKBOX_GUTTER: f32 = 14.;
const HIGHLIGHT_INSET: f32 = 30.;
const THUMB: [u32; 2] = [32, 44];
const MAX_TITLE_WIDTH: f32 = 400.;
const BATCH: usize = 6;
const CACHE_LIMIT: usize = 512;

#[derive(Default)]
struct PublicationInfo {
    publisher: String,
    year: String,
}

// Only change the shelf display. Keep the full publication date in the book.
fn publication_year(date: &str) -> &str {
    date.split(|c: char| !c.is_ascii_digit())
        .find_map(|digits| match digits.len() {
            4 => Some(digits),
            8 => Some(&digits[..4]), // YYYYMMDD
            _ => None,
        })
        .filter(|year| *year != "0000")
        .unwrap_or_default()
}

impl PublicationInfo {
    fn read(path: &Path) -> Self {
        let details = rebook_formats::publication_details(path).unwrap_or_default();
        Self {
            publisher: details
                .publisher
                .unwrap_or_default()
                .trim()
                .chars()
                .take(512)
                .collect(),
            year: publication_year(details.published.as_deref().unwrap_or_default()).to_owned(),
        }
    }
}

// The shelf stores immutable, content-addressed files. Keep just the two
// display strings, including negative results, and never queue a whole library.
#[derive(Default)]
pub(super) struct PublicationCache {
    entries: HashMap<PathBuf, PublicationInfo>,
    order: VecDeque<PathBuf>,
    wanted: Vec<PathBuf>,
    job: BackgroundJob<Vec<(PathBuf, PublicationInfo)>>,
}

impl PublicationCache {
    pub(super) fn begin_frame(&mut self) {
        self.wanted.clear();
        if let Some(results) = self.job.poll() {
            for (path, info) in results {
                if self.entries.len() >= CACHE_LIMIT
                    && let Some(old) = self.order.pop_front()
                {
                    self.entries.remove(&old);
                }
                self.order.push_back(path.clone());
                self.entries.insert(path, info);
            }
        }
    }

    fn lookup(&mut self, path: &Path) -> Option<&PublicationInfo> {
        let entry = self.entries.get(path);
        if entry.is_none()
            && !self.job.is_running()
            && self.wanted.len() < BATCH
            && !self.wanted.iter().any(|p| p == path)
        {
            self.wanted.push(path.to_owned());
        }
        entry
    }

    pub(super) fn spawn(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        wake: impl FnOnce() + Send + 'static,
    ) {
        if self.wanted.is_empty() || self.job.is_running() {
            return;
        }
        let paths = std::mem::take(&mut self.wanted);
        self.job.start(
            runtime,
            move || {
                paths
                    .into_iter()
                    .map(|path| {
                        let info = PublicationInfo::read(&path);
                        (path, info)
                    })
                    .collect()
            },
            wake,
        );
    }
}

pub(super) fn metrics(width: f32) -> ShelfCardMetrics {
    ShelfCardMetrics {
        columns: 1,
        card_width: width,
        card_height: (2. * interface_size(20.) + 16.).ceil().max(64.),
        cover_width: THUMB[0] as f32,
        cover_height: THUMB[1] as f32,
    }
}

pub(super) fn checkbox(rect: Rect) -> Rect {
    Rect::from_center_size(
        pos2(rect.left() + CHECKBOX_GUTTER, rect.center().y),
        Vec2::splat(15.),
    )
}

pub(super) fn paint_checkbox(ui: &Ui, rect: Rect, selected: bool) {
    let square = checkbox(rect);
    let p = palette();
    if selected {
        let shadow = egui::Shadow {
            offset: [0, 1],
            blur: 3,
            spread: 1,
            color: Color32::from_black_alpha(12),
        };
        ui.painter().add(shadow.as_shape(square, 4));
    }
    ui.painter().rect(
        square,
        4.,
        p.surface,
        Stroke::new(
            1.,
            if p.dark {
                p.hovered_stroke
            } else {
                p.pill_stroke
            },
        ),
        StrokeKind::Inside,
    );
    if selected {
        let center = square.center();
        ui.painter().line(
            vec![
                center + vec2(-4., 0.),
                center + vec2(-1., 3.),
                center + vec2(4., -4.),
            ],
            Stroke::new(1.7, p.text),
        );
    }
}

fn or_dash(text: &str) -> &str {
    if text.trim().is_empty() { "—" } else { text }
}

impl ShelfFeature {
    pub(super) fn paint_list_background(
        &self,
        ui: &Ui,
        rect: Rect,
        books: &[LibraryBook],
        index: usize,
        focused: bool,
    ) {
        // Check the filtered order, including neighbours just outside the virtual viewport.
        let checked = |book: &LibraryBook| self.shelf.selected_book_ids.contains(&book.id);
        let next = books.get(index + 1).is_some_and(checked);
        let p = palette();
        if checked(&books[index]) || focused {
            let previous = index > 0 && checked(&books[index - 1]);
            let top = if previous { 0 } else { 12 };
            let bottom = if next { 0 } else { 12 };
            let mut bounds = rect;
            bounds.min.x += HIGHLIGHT_INSET;
            if next {
                // Cover the antialiased edge at fractional display scales.
                bounds.max.y += 1. / ui.pixels_per_point();
            }
            ui.painter().rect_filled(
                bounds,
                egui::CornerRadius {
                    nw: top,
                    ne: top,
                    sw: bottom,
                    se: bottom,
                },
                if p.dark { p.surface } else { p.surface_muted },
            );
        } else if !next {
            ui.painter().hline(
                rect.left() + HIGHLIGHT_INSET + 10. ..=rect.right() - f32::from(COVER_INSET),
                rect.bottom() - 0.5,
                Stroke::new(1., p.border.gamma_multiply(0.55)),
            );
        }
    }

    pub(super) fn paint_list_row(
        &mut self,
        ui: &Ui,
        book: &LibraryBook,
        rect: Rect,
        response: &Response,
        show_tooltip: bool,
    ) {
        let p = palette();
        let y = rect.center().y;
        let left = rect.left() + CHECKBOX_GUTTER + 40.;
        let right = rect.right() - f32::from(COVER_INSET);
        let slot = Rect::from_min_size(
            pos2(left, y - THUMB[1] as f32 / 2.),
            vec2(THUMB[0] as f32, THUMB[1] as f32),
        );
        let cover = book.cover_path.as_deref().and_then(|path| {
            self.pane
                .covers
                .texture_sized(ui.ctx(), &book.id, path, THUMB)
        });
        if let Some(texture) = cover {
            let bounds = cover_contain_rect(slot, texture.size_vec2());
            egui::Image::new(&texture)
                .uv(cover_uv_rect(bounds.size(), texture.size_vec2()))
                .fit_to_exact_size(bounds.size())
                .corner_radius(3.)
                .show_loading_spinner(false)
                .paint_at(ui, bounds);
        } else {
            ui.painter().rect_filled(slot, 5., p.surface_muted);
            paint_icon(
                ui,
                Rect::from_center_size(slot.center(), Vec2::splat(17.)),
                Icon::BookOpen,
                p.icon,
            );
        }

        let format = BookFormat::from_file_name(&book.file_name).map_or("—", BookFormat::label);
        let info = self.publication_info.lookup(&book.path);
        let publisher = or_dash(info.map_or("", |v| &v.publisher));
        let year = or_dash(info.map_or("", |v| &v.year));
        let authors = book.authors.join(", ");
        let author = or_dash(&authors);
        let progress = (self.shelf.active_filter != ShelfFilter::Finished)
            .then(|| self.statistics.badge(&book.id, self.language));
        let start = slot.right() + 14.;
        let right = right - 32.;
        let width = right - start;
        let line = interface_size(20.);
        let mut clipped = false;
        let mut label = |x: f32, end: f32, cy: f32, text: &str, title: bool| {
            let bounds = Rect::from_min_max(
                pos2(x, cy - line / 2.),
                pos2(end.max(x + 1.), cy + line / 2.),
            );
            clipped |= chrome::label(
                ui,
                bounds,
                text,
                FontId::proportional(interface_size(if title { 14. } else { 12. })),
                if title { p.text } else { p.muted },
            );
        };
        let gap = interface_size(16.);
        let max_title = interface_size(MAX_TITLE_WIDTH);
        let top = y - line / 2.;
        let bottom = y + line / 2.;
        if width < interface_size(560.) {
            // Keep the author beside the title even when the other fields wrap.
            let split = start + (width * 0.60).min(max_title + gap);
            let mut details = format.to_owned();
            for value in [year, publisher] {
                if value != "—" {
                    details.push_str(" · ");
                    details.push_str(value);
                }
            }
            label(start, split - gap, top, &book.title, true);
            label(split, right, top, author, false);
            if let Some(progress) = &progress {
                label(start, split - gap, bottom, &details, false);
                label(split, right, bottom, progress, false);
            } else {
                label(start, right, bottom, &details, false);
            }
        } else {
            let progress_x = if progress.is_some() {
                right - interface_size(132.)
            } else {
                right
            };
            let year_x = progress_x - interface_size(72.);
            let title_width = ((year_x - start - 3. * gap) * 0.53).min(max_title);
            let author_x = start + title_width + gap;
            let publisher_x = author_x + (year_x - author_x) * 0.48;
            label(start, author_x - gap, top, &book.title, true);
            label(start, author_x - gap, bottom, format, false);
            label(author_x, publisher_x - gap, y, author, false);
            label(publisher_x, year_x - gap, y, publisher, false);
            label(year_x, progress_x - gap, y, year, false);
            if let Some(progress) = &progress {
                label(progress_x, right, y, progress, false);
            }
        }
        if clipped && show_tooltip {
            let mut tooltip = format!("{}\n{format}\n{author}\n{publisher} · {year}", book.title);
            if let Some(progress) = progress {
                tooltip.push('\n');
                tooltip.push_str(&progress);
            }
            response.clone().on_hover_text(tooltip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_only_the_publication_year() {
        for date in [
            "2021",
            "2021-05",
            "2021-05-10T12:00:00Z",
            "2021年5月",
            "May 2021",
            "20210510",
        ] {
            assert_eq!(publication_year(date), "2021");
        }
        for date in ["", "unknown", "0000-00-00", "04/21", "12345"] {
            assert_eq!(publication_year(date), "");
        }
    }
}
