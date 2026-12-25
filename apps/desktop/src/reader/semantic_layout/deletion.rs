use super::*;

#[derive(Default)]
pub(super) struct State {
    pub(super) result: Option<mpsc::Receiver<Result<(), String>>>,
    paused: bool,
    resume: bool,
    pub(super) refreshing: bool,
    scroll: Option<Demand>,
}

impl DesktopReader {
    pub(in crate::reader) fn cache_to_delete(&self) -> Option<u64> {
        let cache = self.semantic_source.reading_cache.get()?;
        (!self.deleting_cache()
            && cache.available()
            && (cache.has_layout()
                || self.semantic_source.has_layout_results()
                || self.semantic_source.has_passage_charts()
                || self.semantic_layout.passage_chart.is_some()
                || self
                    .semantic_layout
                    .groups
                    .iter()
                    .any(|g| g.result.as_ref().is_some_and(|r| r.has_annotations()))))
        .then(|| cache.ticket().generation())
    }
    pub(in crate::reader) fn deleting_cache(&self) -> bool {
        let state = &self.semantic_layout.deletion;
        state.result.is_some() || state.refreshing
    }
    pub(crate) fn auto_content_paused(&self) -> bool {
        self.semantic_layout.deletion.paused
            || self
                .semantic_source
                .reading_cache
                .get()
                .is_some_and(|cache| !cache.available())
    }
    pub(crate) fn pause_auto_content(&mut self) {
        self.semantic_layout.deletion.paused = true;
    }
    pub(in crate::reader) fn resume_content_after_navigation(&mut self) {
        if !self.auto_content_paused() {
            return;
        }
        if self.deleting_cache() {
            self.semantic_layout.deletion.resume = true;
            return;
        }
        self.semantic_layout.deletion = State::default();
        self.queue_toc_translation();
    }
    pub(in crate::reader) fn observe_user_scroll(&mut self) {
        if !self.auto_content_paused() {
            return;
        }
        if let Ok(now) = self.current_content_request_ranges() {
            let now = canonical(now);
            if self
                .semantic_layout
                .deletion
                .scroll
                .as_ref()
                .is_some_and(|old| {
                    now.iter().any(|(index, sources)| {
                        sources
                            .iter()
                            .any(|source| !relevant(*index, std::slice::from_ref(source), old))
                    })
                })
            {
                self.resume_content_after_navigation();
            } else {
                self.semantic_layout.deletion.scroll = Some(now);
            }
        }
    }
    pub(in crate::reader) fn delete_reading_cache(
        &mut self,
        expected: u64,
        ctx: &egui::Context,
        runtime: &tokio::runtime::Handle,
    ) {
        if self.cache_to_delete() != Some(expected) {
            return;
        }
        let Some(delete) = self
            .semantic_source
            .reading_cache
            .get()
            .and_then(|cache| cache.begin_delete(expected))
        else {
            return;
        };
        self.semantic_layout.deletion = State {
            scroll: self.current_content_request_ranges().ok().map(canonical),
            paused: true,
            ..Default::default()
        };
        self.semantic_layout.passage_chart = None;
        self.cancel_content_plan("delete_book_cache");
        self.discard_prepared_layout();

        // Submit before returning from the confirmation handler. Closing a reader
        // drops only the receiver. The process runtime owns the disk commit.
        let source = self.semantic_source.clone();
        let translations = self.translation_source.clone();
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.semantic_layout.deletion.result = Some(rx);
        runtime.spawn_blocking(move || {
            let outcome = delete
                .commit(|| {
                    source.commit_together(|| {
                        source.clear();
                        source.remove_all_passage_charts();
                        if let Err(error) = translations.clear() {
                            tracing::error!(%error,"translation reset failed")
                        }
                    })
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
    }
    pub(in crate::reader) fn discard_prepared_layout(&mut self) {
        if let Some(worker) = self.semantic_layout.reflow_worker.take() {
            worker.abort()
        }
        self.semantic_layout.reflow_receiver = None;
        self.semantic_layout.visible_scroll_sources = None;
    }
    pub(super) fn poll_cache_delete(&mut self) {
        let Some(rx) = &self.semantic_layout.deletion.result else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("worker stopped".into()),
        };
        self.semantic_layout.deletion.result = None;
        if let Err(error) = outcome {
            tracing::warn!(%error,"cache deletion failed");
            self.show_notice(
                self.language
                    .text(
                        "删除失败，原缓存已保留，请重试",
                        "Could not delete caches. Please try again.",
                    )
                    .into(),
            );
            return;
        }
        self.cancel_text_selection();
        self.translation.clear_error();
        // Keep the accepted TOC labels and reuse them for matching headings.
        self.footnote_loader.invalidate_cache();
        self.discard_prepared_layout();
        self.semantic_layout.presentation_anchor = self.progress_source_range();
        self.semantic_layout.deletion.refreshing = true;
        self.refresh_semantic_layout();
    }
    pub(super) fn cache_reflow_finished(&mut self, success: bool) {
        if !std::mem::take(&mut self.semantic_layout.deletion.refreshing) {
            return;
        }
        if success {
            self.semantic_layout.deletion.scroll =
                self.current_content_request_ranges().ok().map(canonical);
            self.show_notice(
                self.language
                    .text(
                        "已删除本书的 AI 排版缓存、正文译文缓存和段落可视化",
                        "AI layout, body translations and passage charts deleted for this book",
                    )
                    .into(),
            );
            if self.semantic_layout.deletion.resume {
                self.resume_content_after_navigation()
            }
        } else {
            self.show_notice(
                self.language
                    .text(
                        "缓存已删除，页面刷新失败，请重新打开本书",
                        "Caches deleted. Reopen the book to refresh the page.",
                    )
                    .into(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TestViewportReflow, fixture_with_toc};
    use super::*;
    use crate::reader::TranslationTaskMessage;
    use rebook_app_core::reading_cache::BookCache;

    fn populated_reader() -> (DesktopReader, Section, BookCache) {
        let (reader, section, _) = fixture_with_toc(vec![rebook_publication::TocEntry {
            label: "Chapter".into(),
            href: Some(rebook_publication::PublicationUrl::parse("chapter.xhtml").unwrap()),
            children: vec![],
        }]);
        assert!(
            rebook_app_core::environment::paths()
                .unwrap()
                .data
                .starts_with(std::env::temp_dir())
        );
        let cache = BookCache::open(&uuid::Uuid::new_v4().to_string()).unwrap();
        assert!(
            reader
                .semantic_source
                .reading_cache
                .set(cache.clone())
                .is_ok()
        );
        assert_eq!(reader.cache_to_delete(), None);
        reader
            .semantic_source
            .install(0, empty_recognition(&section));
        assert_eq!(reader.cache_to_delete(), Some(0));
        (reader, section, cache)
    }

    #[test]
    fn confirmed_deletion_blocks_late_batches_and_waits_for_reader_navigation() {
        let (mut reader, section, cache) = populated_reader();
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        reader.translation.enabled = true;
        reader.plugin_settings.semantic_layout.enabled = true;
        reader.queue_toc_translation();
        assert!(reader.translation.toc_task.is_pending());
        let first = crate::plugins::prepare_translation_inputs(&section, false)[0]
            .0
            .clone();
        let id = reader.translation.task.begin(TranslationTask {
            section_index: 0,
            settings: reader.plugin_settings.clone(),
            blocks: vec![first.clone()],
        });
        reader.translation.task.take_pending().unwrap();
        let stale = cache.ticket();
        let old_layout = TestViewportReflow::prepare(&mut reader);
        reader.delete_reading_cache(0, &ctx, runtime.handle());
        reader.delete_reading_cache(0, &ctx, runtime.handle());
        assert!(!stale.valid());
        assert!(reader.deleting_cache() && reader.auto_content_paused());
        assert!(!reader.translation.toc_task.is_pending());
        assert!(reader.translation.task.in_flight(id).is_none());
        assert!(!old_layout.adopt(&mut reader));
        drop(runtime); // a blocking commit outlives the UI frame
        reader.poll_cache_delete();
        assert!(reader.semantic_layout.deletion.refreshing);
        assert_eq!(cache.ticket().generation(), 1);
        assert!(!reader.semantic_source.has_layout_results());
        assert!(TestViewportReflow::prepare(&mut reader).adopt(&mut reader));
        assert!(!reader.deleting_cache() && reader.auto_content_paused());
        assert!(reader.translation.enabled && reader.plugin_settings.semantic_layout.enabled);
        reader.queue_toc_translation();
        assert!(!reader.translation.toc_task.is_pending());
        reader.resume_content_after_navigation();
        assert!(reader.translation.toc_task.is_pending());
        assert!(!reader.auto_content_paused());
        reader.complete_translation(TranslationTaskMessage::Batch {
            id,
            translations: vec![BlockTranslation {
                block_index: first.block_index,
                segment_index: first.segment_index,
                text: "stale".into(),
            }],
        });
        assert!(reader.semantic_layout.translations.is_empty());
        assert_eq!(reader.cache_to_delete(), None);
    }

    #[test]
    fn cached_toc_labels_remain_visible_and_are_not_queued_again() {
        let (mut reader, _, _) = populated_reader();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        reader.translation.enabled = true;
        let id = reader.reader.toc_items()[0].id.clone();
        reader.accept_toc_titles(
            std::slice::from_ref(&id),
            &[BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "章节".into(),
            }],
        );
        reader.delete_reading_cache(0, &egui::Context::default(), runtime.handle());
        drop(runtime);
        reader.poll_cache_delete();
        assert!(TestViewportReflow::prepare(&mut reader).adopt(&mut reader));
        assert_eq!(reader.translation.toc_labels[&id], "章节");
        assert_eq!(reader.translation.canonical_titles[&id], "章节");
        reader.resume_content_after_navigation();
        assert!(!reader.translation.toc_task.is_pending());
    }

    #[test]
    fn closing_the_window_immediately_after_confirmation_keeps_the_commit() {
        let (mut reader, _, cache) = populated_reader();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        reader.delete_reading_cache(0, &egui::Context::default(), runtime.handle());
        drop(reader);
        drop(runtime);
        assert_eq!(cache.ticket().generation(), 1);
        assert!(cache.ticket().valid());
    }
}
