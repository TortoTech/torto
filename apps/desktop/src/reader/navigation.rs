use rebook_layout::LayoutViewport;
use rebook_publication::{PublicationUrl, SourceRange};
use rebook_reader::{NavigationAttempt, PageDirection, ReaderSnapshot};

use super::{
    DesktopReader, FollowUp, MarkRetention, PendingTocNavigation, ProgressChange, SceneChange,
    SnapshotEffects, FocusUnitBookmark, FocusReflowKind, logical_dimension,
};

pub(super) const fn snapshot_reanchors_focus(effects: SnapshotEffects) -> bool {
    matches!(effects.scene, SceneChange::Overlays)
}

impl DesktopReader {
    pub(in crate::reader) fn go_to_toc(&mut self, id: &str, target: &PublicationUrl) {
        self.close_thought_popup();
        self.clear_chat_selection();
        self.completion = None;
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.pending_page_turn = None;
        self.pending_reading_unit_turn = None;
        // Until the background layout hands back the new snapshot the selected
        // highlight still marks the old position; focus on the clicked row
        // would light two rows for the whole wait.
        self.ui.toc_keyboard_row = None;
        self.ui.last_auto_scrolled_toc_keyboard_row = None;
        self.pending_toc_navigation = Some(PendingTocNavigation {
            id: id.to_owned(),
            target: target.clone(),
            started: std::time::Instant::now(),
        });
        self.retry_pending_toc_navigation();
    }
    pub(in crate::reader) fn retry_pending_toc_navigation(&mut self) {
        let Some(pending) = self.pending_toc_navigation.clone() else {
            return;
        };
        let attempt_started = std::time::Instant::now();
        let by_id = self
            .reader
            .toc_items()
            .iter()
            .any(|row| row.id == pending.id);
        let attempt = if by_id {
            self.reader.try_go_to_toc(&pending.id)
        } else {
            self.reader.try_go_to_href(&pending.target)
        };
        match attempt {
            Ok(NavigationAttempt::Pending) => {}
            Ok(NavigationAttempt::Ready(result)) => {
                self.pending_toc_navigation = None;
                let focus_anchor = if by_id {
                    self.reader.source_anchor_for_toc(&pending.id)
                } else {
                    self.reader.source_anchor_for_href(&pending.target)
                };
                // The TOC anchor below can be more precise than the first
                // paragraph on the page supplied by the snapshot.
                let mut effects = SnapshotEffects::navigation();
                if self.is_focus_mode() {
                    effects.progress = ProgressChange::Keep;
                }
                self.apply_snapshot(result.snapshot, effects);
                crate::diagnostics::log(
                    "reader.toc_ready",
                    &[
                        crate::diagnostics::Field::F32(
                            "total_ms",
                            pending.started.elapsed().as_secs_f32() * 1000.0,
                        ),
                        crate::diagnostics::Field::Bool("focus", self.is_focus_mode()),
                        crate::diagnostics::Field::F32(
                            "completion_ms",
                            attempt_started.elapsed().as_secs_f32() * 1000.0,
                        ),
                    ],
                );
                if !self.is_focus_mode() {
                    return;
                }
                self.focus_toc_override = by_id.then(|| pending.id.clone());
                if let Some(item) = self
                    .reader
                    .toc_items()
                    .iter()
                    .find(|item| item.id == pending.id)
                {
                    self.snapshot.active_toc_id = Some(item.id.clone());
                    self.snapshot.active_toc_path.clone_from(&item.ancestors);
                    if item.has_children {
                        self.snapshot.active_toc_path.push(item.id.clone());
                    }
                }
                self.focus_anchor = focus_anchor.or_else(|| {
                    self.reader
                        .current_page()
                        .leading_source_range()
                        .map(|range| range.start.clone())
                });
                self.invalidate_focus_units();
                self.focus_unit_index = 0;
                self.focus_target_offset = None;
                self.ui.focus_scroll_motion = None;
                self.save_navigation_progress();
            }
            Err(error) => {
                self.pending_toc_navigation = None;
                self.error = Some(format!("目录跳转失败：{error}"));
            }
        }
        if attempt_started.elapsed().as_millis() >= 16 {
            crate::diagnostics::log(
                "reader.toc_slow_poll",
                &[crate::diagnostics::Field::F32(
                    "elapsed_ms",
                    attempt_started.elapsed().as_secs_f32() * 1000.0,
                )],
            );
        }
    }

    pub(in crate::reader) fn go_to_adjacent_section(&mut self, direction: PageDirection) {
        self.close_thought_popup();
        if self.pending_reading_unit_turn.is_some() {
            return;
        }
        self.clear_chat_selection();
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.focus_toc_override = None;
        self.pending_toc_navigation = None;
        if self.is_focus_mode() && let Some(focus) = self.focus_anchor.clone() {
            let bookmark = FocusUnitBookmark {
                focus,
                viewport: self.capture_focus_reflow_anchor(FocusReflowKind::DocumentLayout),
            };
            let key = rebook_app_core::focus_navigation::UnitKey::capture(&mut self.reader);
            self.focus_history.remember(key, bookmark);
        }
        self.pending_reading_unit_turn = Some(direction);
        self.retry_pending_reading_unit_turn();
    }

    pub(in crate::reader) fn retry_pending_reading_unit_turn(&mut self) {
        let Some(direction) = self.pending_reading_unit_turn else {
            return;
        };
        match self.reader.try_go_to_adjacent_reading_unit(direction) {
            Ok(NavigationAttempt::Pending) => {}
            Ok(NavigationAttempt::Ready(result))
                if result.outcome == rebook_reader::NavigationOutcome::Moved =>
            {
                self.pending_reading_unit_turn = None;
                let focus_anchor = self.reader.current_reading_unit_anchor();
                let mut effects = SnapshotEffects::navigation();
                effects.progress = ProgressChange::Keep;
                self.apply_snapshot(result.snapshot, effects);
                if self.is_focus_mode() {
                    self.focus_anchor = focus_anchor.or_else(|| {
                        self.reader
                            .current_page()
                            .leading_source_range()
                            .map(|range| range.start.clone())
                    });
                }
                // A unit transition inside one spine section must invalidate the
                // continuous layout just like a section transition.
                self.scroll_section = None;
                self.invalidate_focus_units();
                self.focus_unit_index = 0;
                self.focus_target_offset = None;
                self.ui.focus_scroll_motion = None;
                let key = rebook_app_core::focus_navigation::UnitKey::capture(&mut self.reader);
                if self.is_focus_mode() && let Some(bookmark) = self.focus_history.get(&key).cloned() {
                    self.focus_anchor = Some(bookmark.focus);
                    self.focus_reflow_anchor = bookmark.viewport;
                    self.pending_reading_unit_entry = None;
                } else {
                    self.pending_reading_unit_entry = Some(direction);
                }
                self.save_navigation_progress();
            }
            Ok(NavigationAttempt::Ready(_)) => {
                self.pending_reading_unit_turn = None;
                if direction == PageDirection::Next {
                    self.open_completion_page();
                }
            }
            Err(error) => {
                self.pending_reading_unit_turn = None;
                self.error = Some(format!("小节跳转失败：{error}"));
            }
        }
    }

    pub(in crate::reader) fn resize_canvas(&mut self, width: f64, height: f64, raster_scale: f32) {
        let width = logical_dimension(width);
        let height = logical_dimension(height);
        if width == 0 || height == 0 {
            return;
        }
        let Ok(viewport) = LayoutViewport::new(width, height) else {
            return;
        };
        let viewport = viewport.with_raster_scale(raster_scale);
        let pending = self.semantic_layout.pending_viewport;
        if pending.unwrap_or(self.reader.viewport()) == viewport {
            if pending.is_none() {
                // This frame can display the new pagination at the actual viewport size.
                self.semantic_layout.paginated_anchor = None;
                if self.semantic_layout.chat_selection_reflow.as_ref().is_some_and(|anchor| anchor.installed) {
                    self.semantic_layout.chat_selection_reflow = None;
                }
            }
            return;
        }
        self.canvas_size = Some((width, height));
        self.request_viewport_reflow(viewport);
    }

    pub(in crate::reader) fn prefetch(&mut self) {
        let result = self
            .reader
            .prefetch_adjacent()
            .err()
            .map(|error| format!("章节预取失败：{error}"));
        self.error = result;
    }

    pub(in crate::reader) fn toggle_toc(&mut self, id: &str) {
        if !self.ui.expanded_toc.remove(id) {
            self.ui.expanded_toc.insert(id.to_owned());
        }
    }

    pub(in crate::reader) fn install_snapshot(&mut self, snapshot: ReaderSnapshot) {
        self.ui
            .expanded_toc
            .extend(snapshot.active_toc_path.iter().cloned());
        let previous_active_toc_id = self.snapshot.active_toc_id.clone();
        self.snapshot = snapshot;
        if let Some(id) = self.focus_toc_override.as_deref()
            && let Some(item) = self.reader.toc_items().iter().find(|item| item.id == id)
        {
            self.snapshot.active_toc_id = Some(item.id.clone());
            self.snapshot.active_toc_path.clone_from(&item.ancestors);
            if item.has_children {
                self.snapshot.active_toc_path.push(item.id.clone());
            }
        }
        // The selected TOC highlight tracks the reading position, while a
        // keyboard/click focus row is only cleared when the sidebar closes or
        // the tab switches. Once the position moves to another entry the stale
        // focus would keep lighting a second row, so drop it here.
        if self.snapshot.active_toc_id != previous_active_toc_id {
            self.ui.toc_keyboard_row = None;
            self.ui.last_auto_scrolled_toc_keyboard_row = None;
        }
    }

    pub(in crate::reader) fn apply_snapshot(
        &mut self,
        snapshot: ReaderSnapshot,
        effects: SnapshotEffects,
    ) {
        self.focus_toc_override = None;
        if snapshot_reanchors_focus(effects) {
            self.scroll_save_due = None;
            if !self.is_focus_mode() && self.is_scroll_mode() {
                self.cancel_deferred_scroll();
            }
            self.close_thought_popup();
            self.clear_chat_selection();
            self.focus_reflow_anchor = None;
            self.semantic_layout.viewport_anchor = None;
            self.semantic_layout.paginated_anchor = None;
        }
        if snapshot_reanchors_focus(effects) && self.snapshot.location != snapshot.location {
            self.resume_content_after_navigation();
        }
        let previous_section = self.snapshot.location.section_index;
        let target_position = rebook_reader::ReaderPosition {
            section_index: snapshot.location.section_index,
            segment_index: snapshot.location.segment_index,
            page_index: snapshot.location.page_index,
        };
        self.pending_page_turn = None;
        self.pending_reading_unit_turn = None;
        self.pending_toc_navigation = None;
        self.install_snapshot(snapshot);
        // Focus navigation owns a source anchor that can be more precise than the
        // ReaderSession's page-level location. A source refresh or resize rebuilds
        // pagination asynchronously, but must not replace the paragraph selected
        // by the user with the current page's leading range. Only an explicit
        // navigation operation establishes a new anchor here.
        if self.is_focus_mode() && snapshot_reanchors_focus(effects) {
            self.focus_anchor = self
                .reader
                .current_page()
                .leading_source_range()
                .map(|range| range.start.clone());
        }
        if previous_section != target_position.section_index {
            self.scroll_section = None;
            self.invalidate_focus_units();
            self.focus_unit_index = 0;
            self.focus_target_offset = None;
            self.ui.focus_scroll_motion = None;
        }
        if self.is_focus_mode() && matches!(effects.scene, SceneChange::StaticContent) {
            self.invalidate_focus_units();
            self.focus_target_offset = None;
            self.ui.focus_scroll_motion = None;
        }
        if self.is_scroll_mode() {
            self.scroll_target_position = Some(target_position);
        } else {
            self.scroll_target_position = None;
            self.scroll_viewport = None;
        }
        if matches!(effects.scene, SceneChange::Overlays) {
            self.scroll_target_source = None;
        }
        self.selection_toolbar_visible = false;
        self.ui.focus_actions_visible = false;
        self.annotation_note_draft = None;
        self.selection_anchor = None;
        self.focus_selection_anchor = None;
        self.selection = None;
        self.selected_image = None;
        self.image_pointer_state = super::ImagePointerState::Idle;
        match effects.marks {
            MarkRetention::Keep => {}
            MarkRetention::ClearSelectedHighlight => self.selected_highlight_id = None,
        }
        match effects.scene {
            SceneChange::Overlays => self.bump_scene_revision(),
            SceneChange::StaticContent => self.invalidate_page_scenes(),
        }
        self.error = None;
        if matches!(effects.progress, ProgressChange::Persist) {
            self.save_navigation_progress();
        }
        if matches!(effects.prefetch, FollowUp::Run) {
            self.prefetch();
        }
        if matches!(effects.translation, FollowUp::Run) {
            self.queue_visible_section_translation();
        }
    }

    pub(crate) fn progress_locator(&self) -> rebook_publication::LocatorV1 {
        let mut locator = self.reader.current_locator();
        if let Some(source) = self.progress_source_range() {
            locator.source = Some(source);
        }
        if self.format == rebook_formats::BookFormat::Pdf
            && self.pdf_ocr.mode == crate::plugins::PdfOcrViewMode::Reflow
            && let Some(fragment) = self
                .reader
                .current_preceding_anchor(crate::plugins::PDF_PAGE_ANCHOR_PREFIX)
            && let Ok(href) = locator.href.resolve(&format!("#{fragment}"))
        {
            locator.href = href;
        }
        locator
    }

    pub(super) fn progress_source_range(&self) -> Option<SourceRange> {
        if self.is_focus_mode() {
            return self
                .focus_units
                .get(self.focus_unit_index)
                .map(|unit| unit.range.clone())
                .or_else(|| {
                    self.focus_anchor.as_ref().map(|anchor| SourceRange {
                        start: anchor.clone(),
                        end: anchor.clone(),
                    })
                });
        }
        if !self.is_scroll_mode() {
            return None;
        }
        if let Some(source) = &self.scroll_target_source {
            return Some(source.clone());
        }
        let viewport = self.scroll_viewport?;
        let layout = self.scroll_section.as_ref()?;
        let (page_index, page_y) = layout.page_at_content_y(viewport.offset_y.max(0.0))?;
        let page = &layout.pages[page_index].page;
        page.source_range_nearest_y(page_y)
            .or_else(|| page.leading_source_range())
    }

}
