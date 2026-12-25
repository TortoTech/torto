use super::*;

impl ReaderState {
    pub(crate) fn allows_layout(&self) -> bool {
        self.session.style().typesetting.mode == TypesettingMode::Unified
            && interactions::focus_mode_allowed(self)
    }

    pub(crate) fn allow_navigation(&mut self) {
        self.auto_paused = false;
        self.store.wake().allow_progress(&self.book_id);
    }
}

impl MobileReader {
    fn deletable_generation(&self, s: &ReaderState) -> Option<u64> {
        let source = &s.pipeline.semantic;
        (self.cache.available()
            && !self.cache.deleting()
            && (self.cache.has_layout()
                || source.has_layout_results()
                || source.has_passage_charts()
                || s.staged_layout.iter().any(|g| g.result.has_annotations())))
        .then(|| self.cache.ticket().generation())
    }
}

#[uniffi::export]
impl MobileReader {
    pub async fn layout_cache_generation(self: Arc<Self>) -> Result<Option<u64>> {
        work(move || self.with(|s| Ok(self.deletable_generation(s)))).await
    }

    pub async fn delete_layout_cache(self: Arc<Self>, expected: u64) -> Result<Arc<MobilePage>> {
        work(move || {
            self.with(|s| {
                let deletion = self
                    .deletable_generation(s)
                    .filter(|generation| *generation == expected)
                    .and_then(|generation| self.cache.begin_delete(generation))
                    .ok_or_else(|| error("本书的 AI 排版缓存已变化，请重试"))?;
                self.retry_ai();
                let source = &s.pipeline.semantic;
                let translations = &s.pipeline.translation;
                let mut reset = Ok(());
                deletion
                    .commit(|| {
                        source.commit_together(|| {
                            source.clear();
                            source.remove_all_passage_charts();
                            reset = translations.clear().map_err(error);
                        })
                    })
                    .map_err(error)?;
                // Publishing the refreshed page itself must not recreate the deleted cache.
                s.auto_paused = true;
                s.staged_layout.clear();
                s.enhancements = Default::default();
                s.document = None;
                s.selected = None;
                s.selection_start = None;
                s.selection_end = None;
                s.selection_drag_anchor = None;
                reset?;
                reflow::refresh(s)?;
                render(s)
            })
        })
        .await
    }
}
