use crate::plugins::TranslationMode;
use crate::preferences::ReadingMode;
use crate::preferences::layout::{ModeChoice, ReadingLayout};
use crate::settings::{AppliedSettings, ReaderSettingsChange};
use rebook_formats::BookFormat;
use rebook_publication::RenditionLayout;

use super::{DesktopReader, FollowUp, SnapshotEffects};

#[cfg(test)]
#[path = "settings_controller_tests.rs"]
mod tests;

impl DesktopReader {
    pub(crate) fn prepare_feedback_request(&mut self) {
        self.cancel_text_selection();
        self.close_overlay();
    }

    pub(crate) fn take_feedback_request(&mut self) -> bool {
        std::mem::take(&mut self.feedback_requested)
    }

    pub(crate) fn feedback_context(&self, ctx: &egui::Context) -> crate::feedback::OpenContext {
        use crate::feedback::{Book, Location, Reader, Translation, book_document, clipped};
        let mut seed = crate::feedback::OpenContext::shelf(ctx);
        seed.context.source = "reader".into();
        let original = self
            .pdf_ocr_controller
            .as_ref()
            .map(|controller| controller.original_source());
        let book = original.as_deref().unwrap_or(self.source.as_ref()).book();
        let title = clipped(&book.metadata.title, 500);
        seed.context.book = Some(Book {
            title: if title.is_empty() {
                "(missing original title)".into()
            } else {
                title
            },
            authors: book
                .metadata
                .authors
                .iter()
                .map(|v| clipped(v, 200))
                .filter(|v| !v.is_empty())
                .take(30)
                .collect(),
            languages: book
                .metadata
                .languages
                .iter()
                .map(|v| clipped(v, 40))
                .filter(|v| !v.is_empty())
                .take(12)
                .collect(),
            format: self.format.label().into(),
            layout: if book.metadata.layout == RenditionLayout::PrePaginated {
                "fixed"
            } else {
                "reflowable"
            }
            .into(),
        });
        let active = self
            .snapshot
            .active_toc_id
            .as_ref()
            .and_then(|id| self.reader.toc_items().iter().find(|item| &item.id == id));
        let href = self
            .source
            .book()
            .sections
            .get(self.snapshot.location.section_index)
            .map(|s| &s.href);
        let fixed_pdf = self.format == BookFormat::Pdf
            && self.source.book().metadata.layout == RenditionLayout::PrePaginated;
        if fixed_pdf {
            let source = original.as_ref().unwrap_or(&self.source);
            seed.section_payload = Some(crate::feedback::SectionPayload::Pdf(
                std::sync::Arc::downgrade(source), self.snapshot.location.section_index,
            ));
        } else if let Some(href) = href
            && let Ok(section) = self.source.parse_section(self.snapshot.location.section_index)
        {
            let toc_items = self.reader.toc_items();
            let active_pos = active.and_then(|item| toc_items.iter().position(|t| t.id == item.id));
            let block_matches_node = |b: &rebook_publication::Block, node: &str| match b {
                rebook_publication::Block::Text(t) => t.source.as_ref().is_some_and(|s| s.start.node == node),
                rebook_publication::Block::Quote(q) => q.source.as_ref().is_some_and(|s| s.start.node == node),
                rebook_publication::Block::Table(t) => t.source.as_ref().is_some_and(|s| s.start.node == node),
                rebook_publication::Block::Image(i) => i.source.as_ref().is_some_and(|s| s.start.node == node),
                rebook_publication::Block::Figure(f) => f.source.as_ref().is_some_and(|s| s.start.node == node),
                rebook_publication::Block::Note(n) => n.source.as_ref().is_some_and(|s| s.start.node == node),
                _ => false,
            };
            let active_frag = active
                .and_then(|item| item.target.as_ref())
                .filter(|item_href| item_href.path() == href.path())
                .and_then(|item_href| item_href.fragment());
            let start_anchor = active_frag
                .and_then(|frag| section.anchors.iter().find(|a| a.fragment == frag));
            let prev_target = active_pos.and_then(|pos| {
                toc_items[..pos]
                    .iter()
                    .rev()
                    .filter_map(|item| item.target.as_ref())
                    .find(|item_href| item_href.path() == href.path())
            });
            let prev_bound = prev_target.map(|item_href| {
                if let Some(frag) = item_href.fragment() {
                    section
                        .anchors
                        .iter()
                        .find(|a| a.fragment == frag)
                        .and_then(|a| {
                            section
                                .blocks
                                .iter()
                                .position(|b| block_matches_node(b, &a.source.node))
                                .map(|idx| (idx, a.source.text_offset as usize))
                        })
                } else {
                    Some((0, 0))
                }
            });
            let next_frag = active_pos.and_then(|pos| {
                toc_items[pos + 1..]
                    .iter()
                    .filter_map(|item| item.target.as_ref())
                    .find(|item_href| item_href.path() == href.path() && item_href.fragment().is_some())
                    .and_then(|item_href| item_href.fragment())
            });
            let end_anchor = next_frag
                .and_then(|frag| section.anchors.iter().find(|a| a.fragment == frag));
            let start_idx = if let Some(anchor) = start_anchor {
                section.blocks.iter().position(|b| block_matches_node(b, &anchor.source.node))
            } else if active_frag.is_some() {
                None
            } else {
                Some(0)
            };
            let end_idx = if let Some(anchor) = end_anchor {
                section.blocks.iter().position(|b| block_matches_node(b, &anchor.source.node))
            } else if next_frag.is_some() {
                None
            } else {
                Some(section.blocks.len())
            };
            if let (Some(start_idx), Some(end_idx)) = (start_idx, end_idx) {
                let start_offset = start_anchor.map_or(0, |a| a.source.text_offset as usize);
                let end_offset = end_anchor.map(|a| a.source.text_offset as usize);
                let collides_with_prev = prev_bound.is_some_and(|bound| match bound {
                    Some((prev_idx, prev_offset)) => {
                        prev_idx == start_idx && start_offset <= prev_offset
                    }
                    None => true,
                });
                let is_pure_text = |block: &rebook_publication::Block| {
                    matches!(block, rebook_publication::Block::Text(t) if t.content.iter().all(|i| matches!(i, rebook_publication::Inline::Text(_))))
                };
                let slice_blocks = if collides_with_prev {
                    None
                } else if end_idx > start_idx {
                    if start_offset > 0 && !is_pure_text(&section.blocks[start_idx]) {
                        None
                    } else {
                        Some(section.blocks[start_idx..end_idx].to_vec())
                    }
                } else if end_idx == start_idx
                    && let Some(end_off) = end_offset
                    && end_off > start_offset
                    && is_pure_text(&section.blocks[start_idx])
                {
                    let mut single = vec![section.blocks[start_idx].clone()];
                    if let Some(rebook_publication::Block::Text(text)) = single.first_mut() {
                        let mut remaining = end_off;
                        for inline in &mut text.content {
                            if let rebook_publication::Inline::Text(run) = inline {
                                let chars = run.text.chars().count();
                                if remaining == 0 {
                                    run.text.clear();
                                } else if chars > remaining {
                                    run.text = run.text.chars().take(remaining).collect();
                                    remaining = 0;
                                } else {
                                    remaining -= chars;
                                }
                            }
                        }
                    }
                    Some(single)
                } else {
                    None
                };
                if let Some(mut blocks) = slice_blocks {
                    if start_offset > 0
                        && let Some(rebook_publication::Block::Text(text)) = blocks.first_mut()
                    {
                        let mut skip = start_offset;
                        for inline in &mut text.content {
                            if skip == 0 {
                                break;
                            }
                            if let rebook_publication::Inline::Text(run) = inline {
                                let chars = run.text.chars().count();
                                if skip >= chars {
                                    run.text.clear();
                                    skip -= chars;
                                } else {
                                    run.text = run.text.chars().skip(skip).collect();
                                    skip = 0;
                                }
                            }
                        }
                    }
                    if let Ok(bytes) = serde_json::to_vec(&blocks) {
                        let stem = href.path().rsplit('/').next().unwrap_or("section");
                        seed.section_payload = Some(crate::feedback::SectionPayload::Json(format!("{stem}.subsection.json"), bytes));
                    }
                }
            }
        }
        let focus_unit = self.focus_units.get(self.focus_unit_index).filter(|unit| {
            self.is_focus_mode()
                && self.focus_units_ready
                && self.source
                    .book()
                    .sections
                    .get(unit.position.section_index)
                    .is_some_and(|section| section.id == unit.range.start.spine)
        });
        let focus_document = focus_unit
            .and_then(|unit| self.source.book().sections.get(unit.position.section_index))
            .and_then(|section| book_document(section.href.path()));
        let focus = focus_unit
            .filter(|_| focus_document.is_some())
            .and_then(|unit| {
                crate::feedback::FocusLocation::from_source(&unit.range, &unit.paint_ranges)
            });
        seed.context.location = Some(Location {
            chapter: active
                .map(|item| clipped(&item.label, 500))
                .filter(|v| !v.is_empty()),
            document: focus_document.or_else(|| href.and_then(|href| book_document(href.path()))),
            anchor: active
                .and_then(|item| item.target.as_ref())
                .and_then(|href| href.fragment())
                .map(|v| clipped(v, 500))
                .filter(|v| !v.is_empty()),
            page: fixed_pdf.then_some(self.snapshot.location.section_index + 1),
            focus,
        });
        let pdf = self.format == BookFormat::Pdf;
        let reflow = pdf && self.pdf_ocr.mode == super::PdfOcrViewMode::Reflow;
        if reflow {
            seed.pdf_id = Some(self.book_id.clone());
        }
        seed.context.reader = Some(Reader {
            mode: if self.is_focus_mode() {
                "focus"
            } else {
                "classic"
            }
            .into(),
            typesetting: if self.reader.style().typesetting.mode
                == rebook_layout::TypesettingMode::Unified
            {
                "unified"
            } else {
                "original"
            }
            .into(),
            pdf_reflow: (pdf && !reflow).then(|| "off".into()),
            translation: Translation {
                enabled: self.translation.render_enabled,
                target_language: clipped(
                    &self.plugin_settings.resolved_target_language(
                        crate::preferences::AppLanguage::system_translation_target(),
                    ),
                    40,
                ),
            },
        });
        seed
    }

    pub(in crate::reader) fn request_settings(&mut self) {
        self.cancel_text_selection();
        self.close_overlay();
        self.settings_requested = true;
    }

    pub(crate) fn take_settings_request(&mut self) -> bool {
        std::mem::take(&mut self.settings_requested)
    }

    pub(in crate::reader) fn focus_mode_hint(&self) -> &'static str {
        if self.fixed_canvas() {
            self.language.text(
                "固定版式书籍使用原书排版",
                "Fixed-layout books use the original layout",
            )
        } else if self.pdf_ocr.available {
            self.language.text(
                "专注模式需要文字版式，请先切换。",
                "Focus mode requires text reflow. Switch to the text view first.",
            )
        } else {
            self.language.text(
                "请先生成 PDF 文字，再使用专注模式。",
                "Generate PDF text before using Focus mode.",
            )
        }
    }

    pub(in crate::reader) fn request_settings_change(&mut self, change: ReaderSettingsChange) {
        if change == ReaderSettingsChange::Layout(ModeChoice::Focus)
            && !self.focus_mode_allowed()
        {
            let hint = self.focus_mode_hint();
            self.notice_timer
                .show(&mut self.notice, hint.into(), std::time::Instant::now());
            return;
        }
        let keep_overlay = self.ui.overlay==super::ReaderOverlay::TextSettings;
        self.cancel_text_selection();
        if !keep_overlay {
            self.close_overlay();
        }
        self.settings_change_requested = Some(change);
    }

    pub(crate) fn take_settings_change_request(&mut self) -> Option<ReaderSettingsChange> {
        self.settings_change_requested.take()
    }

    pub(crate) fn report_settings_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub(super) fn finish_mode_change(&mut self, mode: ReadingMode) {
        if mode == self.reading_mode {
            return;
        }
        self.close_thought_popup();
        self.ui.classic_sidebar = self.classic_sidebar_state();
        self.reading_mode = mode;
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        if !self.is_focus_mode() {
            self.restore_book_chat_session();
        }
        self.invalidate_focus_units();
        self.focus_target_offset = None;
        self.ui.focus_scroll_motion = None;
        let sidebar = self.ui.classic_sidebar.for_mode(mode);
        self.ui.sidebar_pinned = sidebar.pinned;
        self.ui.sidebar_width = sidebar.width;
        self.set_sidebar_open(sidebar.open);
        self.close_assistant_panel();
        self.ui.focus_actions_visible = false;
        self.focus_toc_override = None;
        self.cancel_text_selection();
    }

    pub(super) fn reset_layout_anchors(&mut self) {
        self.cancel_deferred_scroll();
        self.scroll_target_source = None;
        self.focus_anchor = None;
        self.clear_chat_selection();
        self.semantic_layout.paginated_anchor = None;
        self.semantic_layout.viewport_anchor = None;
        self.focus_reflow_anchor = None;
    }

    pub(crate) fn apply_global_settings(&mut self, settings: &AppliedSettings) {
        if let Some(t)=crate::preferences::themes::live(){self.panel.profiles=t;}
        let layout = ReadingLayout::resolve(
            !self.focus_mode_allowed(),
            settings.reading_mode,
            settings.spread,
        );
        self.apply_reader_settings(settings, layout);
    }

    #[allow(
        clippy::too_many_lines,
        reason = "settings application coordinates reader and translation follow-ups"
    )]
    fn apply_reader_settings(&mut self, settings: &AppliedSettings, layout: ReadingLayout) -> bool {
        let mut plugin_settings = settings.plugin_settings.clone();
        if self.fixed_canvas()
            || (self.format == BookFormat::Pdf
                && self.source.book().metadata.layout == RenditionLayout::PrePaginated)
        {
            plugin_settings.translation_mode = TranslationMode::Replace;
        }
        let language = settings.language;
        let translation_backend_changed = self.plugin_settings.translation_provider
            != plugin_settings.translation_provider
            || self.plugin_settings.translation_model != plugin_settings.translation_model
            || self.plugin_settings.target_language != plugin_settings.target_language
            || self.plugin_settings.providers != plugin_settings.providers;
        let old_ocr_provider = self
            .plugin_settings
            .providers
            .iter()
            .find(|provider| provider.id == self.plugin_settings.ocr_provider);
        let new_ocr_provider = plugin_settings
            .providers
            .iter()
            .find(|provider| provider.id == plugin_settings.ocr_provider);
        let ocr_backend_changed = self.plugin_settings.ocr_provider != plugin_settings.ocr_provider
            || self.plugin_settings.ocr_model != plugin_settings.ocr_model
            || old_ocr_provider != new_ocr_provider;
        let toc_recognition_enable_changed =
            self.plugin_settings.ocr_enabled != plugin_settings.ocr_enabled;
        let translation_mode_changed =
            self.plugin_settings.translation_mode != plugin_settings.translation_mode;

        if let Err(error) = self
            .translation_source
            .set_mode(plugin_settings.translation_mode)
            .and_then(|()| {
                if translation_backend_changed {
                    self.translation_source.clear()
                } else {
                    Ok(())
                }
            })
        {
            self.error = Some(format!(
                "{}: {error}",
                language.text("应用翻译设置失败", "Failed to apply translation settings")
            ));
            return false;
        }

        let mode_changed = self.reading_mode != layout.mode;
        let mut style = self.reader.style();
        layout.apply(&mut style, &settings.typesetting);
        if self.format.is_markdown() {
            style.typesetting.mode = rebook_layout::TypesettingMode::Unified;
        }
        style.focus_footnote_icons =
            self.source.book().metadata.layout != RenditionLayout::PrePaginated;
        if self.focus_mode_allowed(){style.typography.clone_from(&settings.typography);}
        if !self.focus_mode_allowed() {
            style.typesetting.mode = rebook_layout::TypesettingMode::Book;
        }
        self.selection_granularity = settings.selection_granularity;
        let theme = match settings.reader_theme {
            Some(crate::preferences::ReaderTheme::Light) => egui::Theme::Light,
            Some(crate::preferences::ReaderTheme::Dark) => egui::Theme::Dark,
            None => crate::ui::theme(),
        };
        super::apply_theme_colors(&mut style, theme);
        let citation_mode_changed = self.semantic_source.configure_desktop(
            &crate::plugins::pdf_native::cache_identity(&self.book_id,self.rewrite_source.as_ref()),&plugin_settings,
            style.focus_footnote_icons
                && style.typesetting.mode == rebook_layout::TypesettingMode::Unified,
        );
        if citation_mode_changed {
            self.discard_prepared_layout();
            self.invalidate_semantic_plan("presentation_changed");
            let _=self.translation_source.clear();
            self.footnote_loader.invalidate_cache();
        }
        let previous_style = self.reader.style();
        let layout_changed = mode_changed || style.spread != previous_style.spread;
        let position = if layout_changed { self.progress_source_range() } else { None };
        let updated = if citation_mode_changed {
            self.reader.refresh_source_with_style(style)
        } else {
            self.reader.set_style(style)
        };
        match updated {
            Ok(snapshot) => {
                if layout_changed {
                    self.reset_layout_anchors();
                    if layout.mode == ReadingMode::Focus {
                        self.focus_anchor = position.map(|range| range.start);
                    } else if layout.spread == rebook_layout::SpreadMode::Scroll {
                        self.scroll_target_source = position;
                    }
                }
                self.configured_layout=ReadingLayout{mode:settings.reading_mode,spread:settings.spread};
                self.configured_typesetting.clone_from(&settings.typesetting);
                if self.format == BookFormat::Pdf && self.pdf_fonts.typography != settings.typography {
                    self.pdf_fonts.task.cancel();
                    self.pdf_fonts.typography.clone_from(&settings.typography);
                }
                let content_changed = mode_changed
                    || self.reader.style() != previous_style
                    || citation_mode_changed
                    || translation_backend_changed
                    || translation_mode_changed;
                self.plugin_settings = plugin_settings;
                self.language = language;
                if self.focus_style != settings.focus_style {
                    self.focus_style = settings.focus_style;
                    self.bump_scene_revision();
                }
                if self.hide_cursor_in_focus_mode != settings.hide_cursor_in_focus_mode {
                    self.cursor_last_activity = std::time::Instant::now();
                }
                self.hide_cursor_in_focus_mode = settings.hide_cursor_in_focus_mode;
                self.shortcuts.clone_from(&settings.shortcuts);
                self.finish_mode_change(layout.mode);
                self.sync_settings.clone_from(&settings.sync_settings);
                self.sync_password.clone_from(&settings.sync_password);
                self.translation.clear_error();
                if translation_backend_changed {
                    self.translation.task.cancel();
                    self.translation.toc_task.cancel();
                    self.translation.toc_labels.clear();
                    self.translation.canonical_titles.clear();
                }
                if !self.plugin_settings.ocr_enabled {
                    self.pdf_toc.task.cancel();
                    self.pdf_toc.progress.clear();
                } else if toc_recognition_enable_changed || ocr_backend_changed {
                    self.start_pdf_metadata_extraction();
                }
                if content_changed {
                    self.apply_snapshot(
                        snapshot,
                        SnapshotEffects {
                            translation: FollowUp::Run,
                            ..SnapshotEffects::static_content_change()
                        },
                    );
                } else {
                    // Opening reapplies the global settings snapshot. Retain the
                    // worker-prepared scroll layout and precise restored anchor
                    // when the body source and style are already identical.
                    self.queue_visible_section_translation();
                }
                self.queue_toc_translation();
                true
            }
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    language.text("应用阅读设置失败", "Failed to apply reading settings")
                ));
                false
            }
        }
    }
}
