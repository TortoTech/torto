use crate::highlights::StoredHighlight;
use rebook_app_core::highlights::selection::{
    HighlightMatch, SelectionAction, has_highlight, intersects, overlapping_thought_cluster,
    overlapping_thoughts_for_ranges,
};
use rebook_publication::{SourceAnchor, SourceRange};
use rebook_reader::{
    NavigationAttempt, NavigationOutcome, PageDirection, ReaderPosition, SelectionGranularity,
};

use super::{
    AnnotationDraft, DesktopReader, FocusFootnote, FollowUp, MarkRetention, ProgressChange,
    SidebarTab, SnapshotEffects, focus_anchor_block_index, focus_unit_contains_source_range,
};

pub(super) enum ThoughtPopupOrigin {
    Focus,
    ClassicPoint { x: f32, y: f32 },
    Sidebar { jumping: bool },
}

pub(super) struct ThoughtPopup {
    pub(super) origin: ThoughtPopupOrigin,
    pub(super) ids: Vec<String>,
    pub(super) focus_index: Option<usize>,
    pub(super) editing: Option<(String, AnnotationDraft)>,
    pub(super) adding: Option<AnnotationDraft>,
    pub(super) reveal_active: bool,
}

impl ThoughtPopup {
    pub(super) fn active_id(&self) -> Option<&str> {
        self.ids.get(self.focus_index?).map(String::as_str)
    }

    pub(super) fn add_focused(&self) -> bool {
        self.focus_index == Some(self.ids.len())
    }

    pub(super) fn start_adding(&mut self) {
        self.activate(self.ids.len());
        self.adding = Some(AnnotationDraft {
            note: String::new(),
            focus_pending: true,
        });
    }

    pub(super) fn activate(&mut self, index: usize) {
        self.focus_index = Some(index);
        self.reveal_active = true;
    }
}

impl DesktopReader {
    pub(super) fn focus_unit_at_canvas(&mut self, x: f32, y: f32) -> Option<usize> {
        if !self.is_focus_mode() {
            return None;
        }
        let hit = self.hit_test_canvas(x, y, true).ok().flatten()?;
        let selection = self
            .reader
            .selection_between_with_granularity(&hit, &hit, SelectionGranularity::Paragraph)
            .ok()
            .flatten()?;
        let range = selection.ranges.first()?;
        self.focus_units
            .iter()
            .position(|unit| focus_unit_contains_source_range(unit, range))
    }

    pub(in crate::reader) fn focus_clicked_unit(&mut self, x: f32, y: f32) {
        self.ui.focus_actions_visible = false;
        self.focus_toc_override = None;
        if let Some(index) = self.focus_unit_at_canvas(x, y) {
            self.select_focus_unit(index);
        }
    }

    pub(in crate::reader) fn current_focus_unit_is_image(&self) -> bool {
        self.focus_units
            .get(self.focus_unit_index)
            .is_some_and(|unit| unit.is_image)
    }

    fn focus_thought_ranges(&self, index: usize) -> &[SourceRange] {
        self.focus_units.get(index).map_or(&[], |unit| {
            if unit.paint_ranges.is_empty() {
                std::slice::from_ref(&unit.range)
            } else {
                &unit.paint_ranges
            }
        })
    }

    pub(super) fn focus_has_thoughts_at(&self, index: usize) -> bool {
        let ranges = self.focus_thought_ranges(index);
        self.highlights
            .iter()
            .any(|row| row.note.is_some() && intersects(&row.ranges, ranges))
    }

    pub(super) fn focus_thoughts_at(&self, index: usize) -> Vec<StoredHighlight> {
        let ranges = self.focus_thought_ranges(index);
        let mut thoughts: Vec<_> = self
            .highlights
            .iter()
            .filter(|row| row.note.is_some() && intersects(&row.ranges, ranges))
            .cloned()
            .collect();
        thoughts.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        thoughts
    }

    pub(super) fn close_thought_popup(&mut self) {
        if self.thought_popup.take().is_some() {
            self.detach_thought_edit();
        }
    }

    fn open_thought_popup(
        &mut self,
        origin: ThoughtPopupOrigin,
        thoughts: Vec<StoredHighlight>,
        focus_index: Option<usize>,
    ) {
        self.close_thought_popup();
        if !thoughts.is_empty() {
            self.thought_popup = Some(ThoughtPopup {
                origin,
                ids: thoughts.into_iter().map(|thought| thought.id).collect(),
                focus_index,
                editing: None,
                adding: None,
                reveal_active: focus_index.is_some(),
            });
        }
    }

    pub(super) fn open_sidebar_thoughts(&mut self, id: &str) {
        let thoughts = overlapping_thought_cluster(&self.highlights, id);
        let origin = if self.is_focus_mode() {
            ThoughtPopupOrigin::Focus
        } else {
            ThoughtPopupOrigin::Sidebar { jumping: true }
        };
        let active = if self.is_focus_mode() {
            thoughts.iter().position(|row| row.id == id)
        } else {
            None
        };
        self.open_thought_popup(origin, thoughts, active);
    }

    pub(super) fn refresh_thought_popup(&mut self, preferred: Option<&str>) {
        let Some(popup) = &self.thought_popup else {
            return;
        };
        let thoughts = match popup.origin {
            ThoughtPopupOrigin::Focus if self.focus_units_ready => {
                self.focus_thoughts_at(self.focus_unit_index)
            }
            ThoughtPopupOrigin::ClassicPoint { x, y } => self.classic_thoughts_at(x, y).0,
            _ => {
                let seed = popup
                    .active_id()
                    .filter(|id| self.highlights.iter().any(|row| row.id == *id))
                    .or_else(|| {
                        popup
                            .ids
                            .iter()
                            .find(|id| self.highlights.iter().any(|row| row.id == **id))
                            .map(String::as_str)
                    });
                seed.map_or_else(Vec::new, |id| {
                    overlapping_thought_cluster(&self.highlights, id)
                })
            }
        };
        if thoughts.is_empty() {
            self.close_thought_popup();
            return;
        }
        let popup = self.thought_popup.as_mut().unwrap();
        let active = preferred.or_else(|| popup.active_id());
        let index = active
            .and_then(|id| thoughts.iter().position(|row| row.id == id))
            .or_else(|| {
                if popup.add_focused() {
                    Some(thoughts.len())
                } else {
                    popup.focus_index.map(|index| index.min(thoughts.len() - 1))
                }
            });
        let next_active = index
            .and_then(|index| thoughts.get(index))
            .map(|thought| thought.id.as_str());
        popup.reveal_active |= popup.focus_index != index || popup.active_id() != next_active;
        popup.ids = thoughts.into_iter().map(|row| row.id).collect();
        if popup
            .editing
            .as_ref()
            .is_some_and(|(id, _)| !popup.ids.contains(id))
        {
            popup.editing = None;
        }
        popup.focus_index = index;
    }

    pub(super) fn open_focus_thoughts_or_editor(&mut self) {
        // An explicit multi-block selection is the target of a new thought.
        let thoughts = if self.focus_selection_anchor.is_some() && self.selection.is_some() {
            Vec::new()
        } else {
            self.focus_thoughts_at(self.focus_unit_index)
        };
        if thoughts.is_empty() {
            self.close_thought_popup();
            self.ui.focus_actions_visible = true;
            self.annotation_note_draft = Some(AnnotationDraft {
                note: String::new(),
                focus_pending: true,
            });
        } else {
            self.ui.focus_actions_visible = false;
            self.annotation_note_draft = None;
            self.open_thought_popup(ThoughtPopupOrigin::Focus, thoughts, Some(0));
        }
    }

    pub(super) fn toggle_focus_highlight(&mut self) {
        if let Some((ranges, text)) = self.focus_annotation_payload() {
            self.save_selection_annotation(
                ranges,
                text,
                None,
                SelectionAction::Toggle,
                false,
            );
        }
    }

    pub(super) fn focus_has_highlight(&self) -> bool {
        self.focus_annotation_payload().is_some_and(|(ranges, _)| {
            has_highlight(&self.highlights, &ranges, HighlightMatch::Contains)
        })
    }

    pub(super) fn create_focus_highlight(&mut self, note: String) {
        if let Some((ranges, text)) = self.focus_annotation_payload() {
            self.save_selection_annotation(ranges, text, Some(note), SelectionAction::Add, false);
        }
    }

    pub(super) fn add_popup_thought(&mut self, note: String) {
        if let Some(unit) = self
            .focus_units
            .get(self.focus_unit_index)
            .filter(|unit| !unit.is_image)
        {
            let ranges = self.focus_thought_ranges(self.focus_unit_index).to_vec();
            self.save_popup_thought(ranges, unit.text.trim().to_owned(), note);
        }
    }

    pub(super) fn focus_annotation_payload(&self) -> Option<(Vec<SourceRange>, String)> {
        let units = self.focus_action_units();
        let ranges = units
            .iter()
            .filter(|unit| !unit.is_image)
            .flat_map(|unit| {
                if unit.paint_ranges.is_empty() {
                    std::slice::from_ref(&unit.range)
                } else {
                    &unit.paint_ranges
                }
            })
            .cloned()
            .collect::<Vec<_>>();
        let text = units
            .iter()
            .filter(|unit| !unit.is_image)
            .map(|unit| unit.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        (!ranges.is_empty() && !text.is_empty()).then_some((ranges, text))
    }

    pub(in crate::reader) fn hit_test_canvas(
        &mut self,
        x: f32,
        y: f32,
        exact: bool,
    ) -> Result<Option<rebook_reader::ReaderTextHit>, rebook_reader::ReaderError> {
        if self.is_scroll_mode() {
            let Some((position, page_x, page_y)) = self.scroll_page_coordinates(x, y) else {
                return Ok(None);
            };
            self.reader.hit_test_page(position, page_x, page_y, exact)
        } else {
            self.reader.hit_test_current_spread(x, y, exact)
        }
    }

    pub(in crate::reader) fn footnote_source_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<(ReaderPosition, SourceRange)>, rebook_reader::ReaderError> {
        if self.is_scroll_mode() {
            let Some((position, page_x, page_y)) = self.scroll_page_coordinates(x, y) else {
                return Ok(None);
            };
            self.reader
                .footnote_source_at_page(position, page_x, page_y)
                .map(|source| source.map(|source| (position, source)))
        } else {
            self.reader.footnote_source_at_current_spread(x, y)
        }
    }

    pub(in crate::reader) fn internal_link_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Option<rebook_publication::PublicationUrl> {
        let hit = if self.is_scroll_mode() {
            let (position, x, y) = self.scroll_page_coordinates(x, y)?;
            self.reader.book_link_at_page(position, x, y).ok().flatten()
        } else {
            self.reader.book_link_at_current_spread(x, y).ok().flatten()
        };
        hit.filter(|(target, role, _)| {
            target.website_url().is_none()
                && *role == rebook_publication::LinkRole::Normal
                && self.reader.section_index_for_href(target).is_some()
        })
        .map(|(target, _, _)| target)
    }
    pub(in crate::reader) fn website_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Option<(String, egui::Rect)> {
        let (url, bounds, offset) = if self.is_scroll_mode() {
            let (position, px, py) = self.scroll_page_coordinates(x, y)?;
            let (url, bounds) = self
                .reader
                .website_region_at_page(position, px, py)
                .ok()
                .flatten()?;
            (url, bounds, egui::vec2(x - px, y - py))
        } else {
            let (url, bounds) = self
                .reader
                .website_region_at_current_spread(x, y)
                .ok()
                .flatten()?;
            (url, bounds, egui::Vec2::ZERO)
        };
        Some((
            url,
            egui::Rect::from_min_max(
                egui::pos2(bounds[0], bounds[1]),
                egui::pos2(bounds[2], bounds[3]),
            )
            .translate(offset),
        ))
    }

    pub(in crate::reader) fn footnote_reference_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Option<(SourceRange, u32)> {
        let identity = if self.is_scroll_mode() {
            let (position, px, py) = self.scroll_page_coordinates(x, y)?;
            self.reader
                .footnote_reference_at_page(position, px, py)
                .ok()
                .flatten()?
        } else {
            self.reader
                .footnote_reference_at_current_spread(x, y)
                .ok()
                .flatten()?
                .1
        };
        self.focus_units
            .iter()
            .flat_map(|unit| &unit.footnotes)
            .filter_map(super::FocusFootnote::reference)
            .find(|(source, number)| {
                rebook_publication::source_block_identity(source) == identity.0
                    && *number == identity.1
            })
    }

    pub(in crate::reader) fn media_reference_at_canvas(&mut self, x: f32, y: f32) -> Option<rebook_renderer::MediaReferenceHit> {
        if self.reader.style().typesetting.mode != rebook_layout::TypesettingMode::Unified { return None; }
        if self.is_scroll_mode() {
            let (position, px, py) = self.scroll_page_coordinates(x, y)?;
            self.reader.media_reference_at_page(position, px, py).ok().flatten()
        } else {
            self.reader.media_reference_at_current_spread(x, y).ok().flatten()
        }
    }

    pub(in crate::reader) fn citation_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Option<(SourceRange, u32)> {
        if self.is_scroll_mode() {
            let (position, px, py) = self.scroll_page_coordinates(x, y)?;
            self.reader
                .inline_citation_at_page(position, px, py)
                .ok()
                .flatten()
        } else {
            self.reader
                .inline_citation_at_current_spread(x, y)
                .ok()
                .flatten()
                .map(|(_, hit)| hit)
        }
    }

    pub(in crate::reader) fn classic_footnotes_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<Vec<FocusFootnote>>, rebook_reader::ReaderError> {
        if self.is_focus_mode() {
            return Ok(None);
        }
        let Some((position, source)) = self.footnote_source_at_canvas(x, y)? else {
            return Ok(None);
        };
        let Some(section) = self.reader.cached_section_content(position.section_index) else {
            return Ok(None);
        };
        let Some(block_index) = focus_anchor_block_index(&section.blocks, Some(&source.start))
        else {
            return Ok(None);
        };
        let footnotes = self.resolve_semantic_scope_footnotes(&section.blocks, block_index);
        Ok((!footnotes.is_empty()).then_some(footnotes))
    }

    fn source_ranges_contain_canvas_point(
        &mut self,
        ranges: &[rebook_publication::SourceRange],
        x: f32,
        y: f32,
    ) -> Result<bool, rebook_reader::ReaderError> {
        if self.is_scroll_mode() {
            let Some((position, page_x, page_y)) = self.scroll_page_coordinates(x, y) else {
                return Ok(false);
            };
            self.reader
                .source_ranges_contain_point_on_page(position, ranges, page_x, page_y)
        } else {
            self.reader.source_ranges_contain_point(ranges, x, y)
        }
    }

    pub(in crate::reader) fn request_exit(&mut self) {
        self.persist_progress();
        self.ui.focus_footnote_scroll_positions.clear();
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.exit_requested = true;
    }

    pub(in crate::reader) fn begin_text_selection(&mut self, x: f32, y: f32) {
        self.clear_chat_selection();
        self.focus_selection_anchor = None;
        self.selection_toolbar_visible = false;
        self.annotation_note_draft = None;
        match self.hit_test_canvas(x, y, true) {
            Ok(anchor) => {
                self.selection_anchor = anchor;
                self.selection = None;
                self.selected_highlight_id = None;
                self.bump_scene_revision();
            }
            Err(error) => self.error = Some(format!("选择文字失败：{error}")),
        }
    }

    pub(in crate::reader) fn update_text_selection(&mut self, x: f32, y: f32) {
        let Some(anchor) = self.selection_anchor.clone() else {
            return;
        };
        let result = self.hit_test_canvas(x, y, false).and_then(|focus| {
            focus.map_or(Ok(None), |focus| {
                self.reader.selection_between_with_granularity(
                    &anchor,
                    &focus,
                    self.selection_granularity,
                )
            })
        });
        match result {
            Ok(selection) if self.selection != selection => {
                self.selection = selection;
                self.bump_scene_revision();
            }
            Ok(_) => {}
            Err(error) => self.error = Some(format!("选择文字失败：{error}")),
        }
    }

    fn classic_thoughts_at(&mut self, x: f32, y: f32) -> (Vec<StoredHighlight>, Option<String>) {
        let candidates = self
            .highlights
            .iter()
            .map(|row| (row.id.clone(), row.note.is_some(), row.ranges.clone()))
            .collect::<Vec<_>>();
        let mut plain = None;
        for (id, has_note, ranges) in candidates {
            let hit = self
                .source_ranges_contain_canvas_point(&ranges, x, y)
                .unwrap_or(false);
            // A thought's underline straddles the bottom edge of the text hitbox.
            if hit
                || has_note
                    && self
                        .source_ranges_contain_canvas_point(&ranges, x, y - 2.0)
                        .unwrap_or(false)
            {
                if has_note {
                    return (overlapping_thought_cluster(&self.highlights, &id), Some(id));
                }
                plain.get_or_insert((id, ranges));
            }
        }
        if let Some((id, ranges)) = plain {
            return (
                overlapping_thoughts_for_ranges(&self.highlights, &ranges),
                Some(id),
            );
        }
        (Vec::new(), None)
    }

    pub(in crate::reader) fn finish_text_selection(&mut self, x: f32, y: f32, moved: bool) {
        self.close_thought_popup();
        if moved {
            self.update_text_selection(x, y);
            if self.selection.is_none() {
                self.selection_anchor = None;
            }
            self.selection_toolbar_visible = self.selection.is_some();
            return;
        }

        let (thoughts, hit_id) = self.classic_thoughts_at(x, y);
        if thoughts.is_empty() && self.selection_granularity != SelectionGranularity::Free {
            match self.hit_test_canvas(x, y, true).and_then(|hit| {
                hit.map_or(Ok(None), |hit| {
                    self.reader
                        .selection_between_with_granularity(&hit, &hit, self.selection_granularity)
                        .map(|selection| selection.map(|selection| (hit, selection)))
                })
            }) {
                Ok(Some((hit, selection))) => {
                    self.selection_anchor = Some(hit);
                    self.selection = Some(selection);
                    self.selection_toolbar_visible = true;
                    self.annotation_note_draft = None;
                    self.selected_highlight_id = None;
                    self.bump_scene_revision();
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    self.error = Some(format!("Text selection failed: {error}"));
                    return;
                }
            }
        }

        self.selection_toolbar_visible = false;
        self.annotation_note_draft = None;
        self.selection_anchor = None;
        self.focus_selection_anchor = None;
        self.selection = None;
        self.bump_scene_revision();
        self.selected_highlight_id = hit_id;
        if !thoughts.is_empty() {
            self.open_thought_popup(ThoughtPopupOrigin::ClassicPoint { x, y }, thoughts, None);
        } else if self.selected_highlight_id.is_some() {
            self.ui.sidebar_tab = SidebarTab::Highlights;
            self.set_sidebar_open(true);
        }
    }

    pub(in crate::reader) fn cancel_text_selection(&mut self) {
        self.selection_toolbar_visible = false;
        self.annotation_note_draft = None;
        self.selection_anchor = None;
        self.focus_selection_anchor = None;
        if self.selection.take().is_some() {
            self.bump_scene_revision();
        }
    }

    pub(in crate::reader) fn create_highlight(&mut self,note:Option<String>) {
        if let Some(selection)=&self.selection {
            self.save_selection_annotation(selection.ranges.clone(),selection.text.clone(),note,rebook_app_core::highlights::selection::SelectionAction::Add,true);
        }
    }

    pub(in crate::reader) fn go_to_highlight(&mut self, id: &str) {
        let Some(anchor) = self
            .highlights
            .iter()
            .find(|highlight| highlight.id == id)
            .and_then(|highlight| highlight.ranges.first())
            .map(|range| range.start.clone())
        else {
            return;
        };
        match self.reader.go_to_source(&anchor) {
            Ok(result) => {
                let focus = self.is_focus_mode();
                if focus {
                    self.reanchor_focus_view(anchor.clone());
                }
                self.apply_snapshot(
                    result.snapshot,
                    SnapshotEffects {
                        marks: MarkRetention::Keep,
                        // Focus mode saves the position below, once the highlight's
                        // own anchor has replaced the page the snapshot names.
                        progress: if focus {
                            ProgressChange::Keep
                        } else {
                            ProgressChange::Persist
                        },
                        ..SnapshotEffects::navigation()
                    },
                );
                if focus {
                    self.focus_anchor = Some(anchor);
                    if let Some(store)=&self.progress_store {store.wake().allow_progress(&self.book_id);}
                    self.persist_progress();
                }
                self.selected_highlight_id = Some(id.to_owned());
            }
            Err(error) => self.error = Some(format!("高亮跳转失败：{error}")),
        }
    }

    /// Points the focus-mode view at `anchor` and drops the focus units and
    /// scroll targets that still describe the previous reading unit.
    ///
    /// Focus units belong to one reading unit, and the scroll viewport keeps the
    /// session position on them. A highlight in another chapter therefore
    /// leaves the reader on the paragraph it came from, so the jump has to
    /// re-anchor before the next frame rebuilds the units.
    fn reanchor_focus_view(&mut self, anchor: SourceAnchor) {
        self.focus_anchor = Some(anchor);
        self.scroll_section = None;
        self.invalidate_focus_units();
        self.focus_target_offset = None;
        self.ui.focus_scroll_motion = None;
    }

    pub(in crate::reader) fn set_sidebar_tab(&mut self, tab: SidebarTab) {
        if self.ui.sidebar_tab != tab {
            self.ui.toc_keyboard_row = None;
            self.ui.last_auto_scrolled_toc_keyboard_row = None;
        }
        self.ui.sidebar_tab = tab;
    }

    pub(in crate::reader) fn turn_page(&mut self, direction: PageDirection) {
        if self.pending_page_turn.is_some() {
            return;
        }
        self.close_thought_popup();
        self.clear_chat_selection();
        self.pending_page_turn = Some(direction);
        self.retry_pending_page_turn();
    }

    pub(in crate::reader) fn retry_pending_page_turn(&mut self) {
        let Some(direction) = self.pending_page_turn else {
            return;
        };
        let previous_section = self.snapshot.location.section_index;
        let previous_segment = self.snapshot.location.segment_index;
        let result = self.reader.try_turn_page(direction);
        if result.is_err() {
            self.pending_page_turn = None;
        }
        match result {
            Ok(NavigationAttempt::Pending) => {}
            Ok(NavigationAttempt::Ready(result)) => {
                let moved = result.outcome == NavigationOutcome::Moved;
                if !moved && direction == PageDirection::Next {
                    self.pending_page_turn = None;
                    self.open_completion_page();
                    return;
                }
                let section_changed = result.snapshot.location.section_index != previous_section;
                let segment_changed = result.snapshot.location.segment_index != previous_segment;
                self.apply_snapshot(
                    result.snapshot,
                    SnapshotEffects {
                        prefetch: if moved && (section_changed || segment_changed) {
                            FollowUp::Run
                        } else {
                            FollowUp::None
                        },
                        translation: if moved { FollowUp::Run } else { FollowUp::None },
                        progress: if moved {
                            ProgressChange::Persist
                        } else {
                            ProgressChange::Keep
                        },
                        ..SnapshotEffects::navigation()
                    },
                );
            }
            Err(error) => self.error = Some(format!("翻页失败：{error}")),
        }
    }
}
