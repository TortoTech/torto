//! A viewport pins complete layout segments, not an entire book or TOC unit.
use super::*;
use rebook_reader::ScrollNeighbor;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Edge {
    #[default]
    More,
    Pending,
    End,
    Failed,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct ClassicWindow {
    before: Edge,
    after: Edge,
    deferred: f32,
}

impl ClassicWindow {
    pub(super) fn can_extend_after(self) -> bool {
        matches!(self.after, Edge::More | Edge::Pending)
    }
}

fn same_segment(a: ReaderPosition, b: ReaderPosition) -> bool {
    a.section_index == b.section_index && a.segment_index == b.segment_index
}

impl ScrollSectionLayout {
    // Only remove entire segments. Protect both the frame we just painted and
    // the offset after egui applied this frame's input.
    fn retained_pages(&self, top: f32, bottom: f32, height: f32) -> std::ops::Range<usize> {
        let mut start = 0;
        let mut end = self.pages.len();
        for i in 1..self.pages.len() {
            if same_segment(self.pages[i - 1].position, self.pages[i].position) {
                continue;
            }
            if self.page_tops[i] < top - 3.0 * height {
                start = i;
            } else if self.page_tops[i] > bottom + 3.0 * height {
                end = i;
                break;
            }
        }
        start..end
    }
}

impl DesktopReader {
    // Opening/zooming a book must not overwrite its durable locator. Real
    // movement, including movement inside one display list, enables saving.
    // The existing shelf/exit flush can also consume the ticket before idle.
    pub(super) fn track_scroll_progress(
        &mut self,
        ctx: &egui::Context,
        previous: Option<ScrollViewportState>,
        restoring: bool,
    ) {
        let now = Instant::now();
        if !restoring
            && previous
                .zip(self.scroll_viewport)
                .is_some_and(|(a, b)| a.size == b.size && (a.offset_y - b.offset_y).abs() > 0.1)
        {
            self.observe_user_scroll();
            let Some(store) = &self.progress_store else {return};
            store.wake().allow_progress(&self.book_id);
            self.scroll_save_due = Some(now + Duration::from_millis(300));
        }
        if let Some(due) = self.scroll_save_due
            && due > now
        {
            crate::ui::request_repaint_in(ctx, due - now);
        }
    }

    pub(super) fn save_settled_scroll(&mut self, runtime: &tokio::runtime::Runtime) {
        if !self
            .scroll_save_due
            .is_some_and(|due| due <= Instant::now())
        {
            return;
        }
        self.scroll_save_due = None;
        if let Some(store) = &self.progress_store
            && let Some(save) = store.prepare_scroll_save(&self.book_id, self.progress_locator())
        {
            runtime.spawn_blocking(move || {
                if let Err(error) = save() {
                    tracing::warn!(%error, "failed to persist scroll position");
                }
            });
        }
    }

    pub(super) fn cancel_deferred_scroll(&mut self) {
        self.pending_keyboard_scroll_delta = 0.0;
        if let Some(layout) = &mut self.scroll_section
            && layout.classic.is_some_and(|window| window.deferred != 0.0)
            && let Some(window) = &mut Arc::make_mut(layout).classic
        {
            window.deferred = 0.0;
        }
    }

    // An unloaded edge is never a book boundary. A new gesture also retries
    // a failed fetch without continuously resubmitting a broken section.
    pub(super) fn defer_edge_scroll(&mut self, direction: PageDirection, delta: f32) -> bool {
        let Some((layout, viewport)) = self.scroll_section.as_mut().zip(self.scroll_viewport)
        else {
            return false;
        };
        let Some(window) = Arc::make_mut(layout).classic.as_mut() else {
            return false;
        };
        let edge = match direction {
            PageDirection::Previous => &mut window.before,
            PageDirection::Next => &mut window.after,
        };
        if *edge == Edge::End {
            return true;
        }
        if *edge == Edge::Failed {
            *edge = Edge::More;
        }
        let limit = viewport.size.y * 0.8;
        if window.deferred.signum() != delta.signum() {
            window.deferred = 0.0;
        }
        window.deferred = (window.deferred + delta).clamp(-limit, limit);
        false
    }

    fn extend_scroll_edge(
        &mut self,
        ctx: &egui::Context,
        edge: &mut Edge,
        position: ReaderPosition,
        direction: PageDirection,
    ) -> Vec<ReaderSectionPage> {
        if matches!(edge, Edge::More | Edge::Pending) {
            let wake = ctx.clone();
            *edge = match self
                .reader
                .try_scroll_neighbor(position, direction, move || wake.request_repaint())
            {
                Ok(ScrollNeighbor::Ready(pages)) => {
                    *edge = Edge::More;
                    return pages;
                }
                Ok(ScrollNeighbor::Pending) => Edge::Pending,
                Ok(ScrollNeighbor::Boundary) => Edge::End,
                Err(error) => {
                    tracing::warn!(%error, ?direction, "scroll neighbour unavailable");
                    Edge::Failed
                }
            };
        }
        Vec::new()
    }

    pub(super) fn maintain_classic_scroll(
        &mut self,
        ui: &egui::Ui,
        painted: &ScrollSectionLayout,
        output: &egui::scroll_area::ScrollAreaOutput<()>,
        scale: f32,
    ) {
        let Some((old, viewport)) = self.scroll_section.clone().zip(self.scroll_viewport) else {
            return;
        };
        let Some(mut window) = old.classic else {
            return;
        };
        let (Some(first), Some(last)) = (old.pages.first(), old.pages.last()) else {
            return;
        };
        if self.semantic_layout.viewport_anchor.is_some()
            || viewport.size.y <= 0.0
            || painted
                .pages
                .first()
                .is_none_or(|p| !Arc::ptr_eq(&p.page, &first.page))
        {
            return;
        }
        let ctx = ui.ctx();
        let height = viewport.size.y;
        let next_y = output.state.unclamped_offset().y / scale;
        let top = viewport.offset_y.min(next_y);
        let bottom = viewport.offset_y.max(next_y) + height;
        let keep = old.retained_pages(top, bottom, height);
        let mut pages = if top < 1.25 * height {
            self.extend_scroll_edge(
                ctx,
                &mut window.before,
                first.position,
                PageDirection::Previous,
            )
        } else {
            Vec::new()
        };
        let tail = if bottom > old.content_height - 1.25 * height {
            self.extend_scroll_edge(ctx, &mut window.after, last.position, PageDirection::Next)
        } else {
            Vec::new()
        };
        let prefix = pages.len();
        if keep.start > 0 {
            window.before = Edge::More;
        }
        if keep.end < old.pages.len() {
            window.after = Edge::More;
        }
        let forward = window.deferred < 0.0;
        let edge = if forward { window.after } else { window.before };
        let at_edge = if forward {
            next_y + height >= old.content_height - 1.0
        } else {
            next_y <= 1.0
        };
        if !at_edge || matches!(edge, Edge::End | Edge::Failed) {
            window.deferred = 0.0;
        } else if (forward && !tail.is_empty()) || (!forward && prefix > 0) {
            self.pending_keyboard_scroll_delta = std::mem::take(&mut window.deferred);
        }
        if prefix == 0 && tail.is_empty() && keep.len() == old.pages.len() {
            let height_remaining = old.content_height - next_y - height;
            if Some(window) != old.classic {
                let mut updated = old;
                Arc::make_mut(&mut updated).classic = Some(window);
                self.scroll_section = Some(updated);
                ctx.request_repaint();
            }
            for (edge, y, align) in [
                (
                    window.before,
                    output.inner_rect.top() + 6.0,
                    egui::Align2::CENTER_TOP,
                ),
                (
                    window.after,
                    output.inner_rect.bottom() - 6.0,
                    egui::Align2::CENTER_BOTTOM,
                ),
            ] {
                if (align == egui::Align2::CENTER_TOP && next_y > 1.0)
                    || (align == egui::Align2::CENTER_BOTTOM && height_remaining > 1.0)
                {
                    continue;
                }
                let label = match edge {
                    Edge::Pending => "加载中…",
                    Edge::Failed => "加载失败，继续滚动重试",
                    _ => continue,
                };
                ui.painter().text(
                    egui::pos2(output.inner_rect.center().x, y),
                    align,
                    label,
                    egui::FontId::proportional(13.0),
                    ui.visuals().text_color(),
                );
            }
            return;
        }
        let original_y = old.content_y(keep.start, 0.0);
        pages.extend_from_slice(&old.pages[keep]);
        pages.extend(tail);
        let layout = ScrollSectionLayout::build(
            self.reader.current_reading_unit_sections().start,
            self.reader.reading_unit_location().index,
            pages,
            self.pdf_zoom_enabled(),
            Some(window),
        );
        // Include the first page's changing top margin as well as page heights.
        let shift = layout.content_y(prefix, 0.0) - original_y;
        let mut state = output.state;
        state.rebase_vertical(shift * scale, (layout.content_height - height) * scale);
        state.store(ctx, output.id);
        self.scroll_viewport = Some(ScrollViewportState {
            offset_y: viewport.offset_y + shift,
            ..viewport
        });
        for offset in [
            &mut self.pdf_zoom.scroll_target,
            &mut self.pdf_zoom.progress_lock,
        ]
        .into_iter()
        .flatten()
        {
            *offset += shift;
        }
        self.scroll_section = Some(Arc::new(layout));
        self.bump_scene_revision();
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebook_publication::{
        Book, BookSource, PublicationError, PublicationUrl, Resource, SpineItemId, TocEntry,
    };

    struct Chapters(Book, Section);

    impl BookSource for Chapters {
        fn book(&self) -> &Book {
            &self.0
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            let mut section = self.1.clone();
            section.id = self.0.sections[index].id.clone();
            section.href = self.0.sections[index].href.clone();
            for block in &mut section.blocks {
                if let Block::Text(text) = block
                    && let Some(source) = &mut text.source
                {
                    source.start.spine = section.id.clone();
                    source.end.spine = section.id.clone();
                }
            }
            Ok(section)
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::InvalidPublicationUrl(href.to_string()))
        }
    }

    fn chapters() -> DesktopReader {
        let (mut desktop, mut section, _) = super::super::semantic_layout::tests::fixture();
        section.blocks.truncate(2);
        let mut book = desktop.source.book().clone();
        book.sections = (0..20)
            .map(|n| {
                let mut item = book.sections[0].clone();
                item.id = SpineItemId::new(format!("c{n}")).unwrap();
                item.href = PublicationUrl::parse(&format!("c{n}.xhtml")).unwrap();
                item
            })
            .collect();
        book.table_of_contents = book
            .sections
            .iter()
            .map(|item| TocEntry {
                label: item.href.to_string(),
                href: Some(item.href.clone()),
                children: vec![],
            })
            .collect();
        desktop.source = Arc::new(Chapters(book, section));
        desktop.reader = ReaderSession::open_with_fonts(
            desktop.source.clone(),
            LayoutViewport::new(600, 400).unwrap(),
            ReaderStyle {
                spread: SpreadMode::Scroll,
                ..Default::default()
            },
            crate::fonts::embedded_reader_fonts(),
        )
        .unwrap();
        desktop.reading_mode = ReadingMode::Classic;
        desktop.snapshot = desktop.reader.snapshot();
        desktop.scroll_section = None;
        desktop.scroll_viewport = None;
        desktop.scroll_target_position = Some(snapshot_position(&desktop.snapshot));
        desktop
    }

    fn frame(desktop: &mut DesktopReader, ctx: &egui::Context, delta: f32) {
        let size = egui::vec2(600., 400.);
        let mut events = vec![egui::Event::PointerMoved(egui::pos2(300., 200.))];
        if delta != 0.0 {
            events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                source: if delta > 0.0 {
                    egui::MouseWheelSource::Trackpad
                } else {
                    egui::MouseWheelSource::Momentum
                },
                phase: egui::TouchPhase::Move,
                delta: egui::vec2(0., delta),
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ui| {
                desktop.scroll_content(ui, size, None, egui::Color32::WHITE, false);
            },
        );
        output.textures_delta.clear();
        desktop.reader.wait_for_prefetch().unwrap();
        assert!(desktop.error.is_none(), "{:?}", desktop.error);
        assert!(desktop.completion.is_none());
    }

    #[test]
    fn momentum_crosses_sections_in_both_directions_and_evicts_distant_pages() {
        let mut reader = chapters();
        let ctx = egui::Context::default();
        for _ in 0..5 {
            frame(&mut reader, &ctx, 0.0);
        }
        let mut both_visible = false;
        for _ in 0..500 {
            frame(&mut reader, &ctx, -110.0);
            let layout = reader.scroll_section.as_ref().unwrap();
            let visible = layout.visible_pages(reader.scroll_viewport.unwrap());
            both_visible |= visible
                .windows(2)
                .any(|p| p[0].section_index != p[1].section_index);
            if layout.classic.unwrap().after == Edge::End
                && reader.snapshot.location.section_index == 19
            {
                break;
            }
        }
        assert!(both_visible);
        assert_eq!(reader.snapshot.location.section_index, 19);
        assert!(
            reader
                .scroll_section
                .as_ref()
                .unwrap()
                .pages
                .first()
                .unwrap()
                .position
                .section_index
                > 10
        );
        for _ in 0..8 {
            frame(&mut reader, &ctx, -110.0);
        }
        for _ in 0..500 {
            frame(&mut reader, &ctx, 110.0);
            if reader.snapshot.location.section_index == 0 {
                break;
            }
        }
        assert_eq!(reader.snapshot.location.section_index, 0);
        assert_eq!(reader.snapshot.active_toc_id.as_deref(), Some("0"));
        assert!(
            reader
                .scroll_section
                .as_ref()
                .unwrap()
                .pages
                .last()
                .unwrap()
                .position
                .section_index
                < 10
        );
    }

    #[test]
    fn prepending_keeps_target_stationary_and_idle_frames_stop_mutating_the_window() {
        let mut reader = chapters();
        let ctx = egui::Context::default();
        let href = reader.source.book().sections[9].href.clone();
        let result = reader.reader.go_to_href(&href).unwrap();
        reader.snapshot = result.snapshot;
        let position = snapshot_position(&reader.snapshot);
        reader.scroll_target_position = Some(position);
        let y = reader
            .current_scroll_layout()
            .unwrap()
            .content_y_for_position(position, 0.)
            .unwrap();
        for _ in 0..10 {
            frame(&mut reader, &ctx, 0.);
            let layout = reader.scroll_section.as_ref().unwrap();
            let actual = layout.content_y_for_position(position, 0.).unwrap()
                - reader.scroll_viewport.unwrap().offset_y;
            assert!((actual - y).abs() < 1., "{actual} versus {y}");
            assert_eq!(reader.snapshot.location.section_index, 9);
        }
        let rev = reader.scene_revision;
        frame(&mut reader, &ctx, 0.);
        assert_eq!(reader.scene_revision, rev);
    }
}
