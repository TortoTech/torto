use super::{
    DesktopReader, FocusedMark, FocusedMarkKind, ScrollSectionLayout, SnapshotEffects,
    TranslationTask,
};
use crate::platform::UserEvent;
use crate::plugins::BlockTranslation;
use crate::plugins::semantic_layout::{
    Recognition, block_ranges, empty_recognition, fingerprint, log_scope, needs_recognition,
    recognition_groups, recognize_visible, scope_section,
};
use rebook_publication::{BookSource, RenditionLayout, Section, SourceRange};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod batching;
mod deletion;
mod enhancements;
mod preparation;
mod passage_chart;

const SETTLE: Duration = rebook_app_core::reading_ai::SETTLE;
const VIEWPORT_SETTLE: Duration = Duration::from_millis(120);
type Key = (usize, usize, Option<usize>);
type Demand = Vec<(usize, Vec<SourceRange>)>;

/// Only retain the last viewport's source ranges. A weak layout identity lets
/// reflow or segment eviction invalidate them without pinning any pages.
struct VisibleScrollSources {
    layout: std::sync::Weak<ScrollSectionLayout>,
    top: f32,
    height: f32,
    ranges: Demand,
}

#[derive(Clone)]
struct Job {
    id: String,
    started: Instant,
    provider: crate::plugins::AiProvider,
    model: String,
    index: usize,
    offset: usize,
    target: std::ops::Range<usize>,
    section: Section,
    hash: String,
    scope_sources: Vec<SourceRange>,
}
impl Job {
    fn log(&self, event: &str, mut details: serde_json::Value) {
        details["job_id"] = serde_json::json!(self.id);
        details["elapsed_ms"] = serde_json::json!(self.started.elapsed().as_millis());
        details["section_index"] = serde_json::json!(self.index);
        details["target"] = serde_json::json!([
            self.offset + self.target.start,
            self.offset + self.target.end
        ]);
        details["context"] =
            serde_json::json!([self.offset, self.offset + self.section.blocks.len()]);
        details["fingerprint"] = serde_json::json!(self.hash);
        crate::plugins::semantic_layout::diagnostic_event(
            &self.provider,
            &self.model,
            event,
            details,
        );
    }
}
struct Group {
    index: usize,
    range: std::ops::Range<usize>,
    sources: Vec<SourceRange>,
    hash: String,
    result: Option<Recognition>,
}

pub(super) struct ChatSelectionReflow {
    screen_top: Option<f32>,
    pub(super) installed: bool,
}

#[derive(Default)]
pub(super) struct SemanticLayoutState {
    deletion: deletion::State,
    pub(super) scheduler: rebook_app_core::reading_ai::Scheduler,
    pub(super) pending_viewport: Option<rebook_layout::LayoutViewport>,
    pub(super) viewport_reflow_at: Option<Instant>,
    pub(super) viewport_anchor: Option<super::FocusReflowAnchor>,
    pub(super) paginated_anchor: Option<rebook_layout::PageTextStart>,
    pub(super) chat_selection_reflow: Option<ChatSelectionReflow>,
    pub(super) presentation_anchor: Option<SourceRange>,
    expert_translation: bool,
    semantic_config: Option<(
        crate::plugins::semantic_layout::SemanticLayoutSettings,
        Option<crate::plugins::AiProvider>,
        Option<crate::plugins::AiProvider>,
        crate::plugins::semantic_layout::LayoutModelProtocol,
        String,
    )>,
    translation_config: Option<(
        String,
        String,
        crate::plugins::ReasoningEffort,
        Option<crate::plugins::AiProvider>,
    )>,
    demand: Demand,
    visible_scroll_sources: Option<VisibleScrollSources>,
    settled: Option<Instant>,
    next_poll: Option<Instant>,
    worker: Option<tokio::task::JoinHandle<()>>,
    active: Option<Job>,
    receiver: Option<mpsc::Receiver<(Job, Result<Recognition, String>)>>,
    enhancements: enhancements::State,
    passage_chart: Option<passage_chart::PendingPassageChart>,
    passage_chart_translated: bool,
    done: HashMap<(usize, usize), String>,
    groups: Vec<Group>,
    translations: HashMap<Key, BlockTranslation>,
    pub(super) failed: HashSet<Key>,
    pub(super) originals: HashMap<usize, std::sync::Arc<Section>>,
    pub(super) title_links: HashMap<(usize, usize), Vec<String>>,
    batch_plans: std::cell::RefCell<HashMap<usize, std::sync::Arc<batching::SectionPlan>>>,
    hashes: HashMap<usize, String>,
    pub(super) inputs: HashMap<usize, Vec<(crate::plugins::TranslationBlockInput, SourceRange)>>,
    prepared_raw: Option<Demand>,
    prepared_with_translation: bool,
    translation_input_revision: u64,
    expanded: Demand,
    prepare_worker: Option<tokio::task::JoinHandle<()>>,
    prepare_receiver: Option<mpsc::Receiver<preparation::Prepared>>,
    revision: u64,
    reflow_version: u64,
    reflow_dirty: bool,
    reflow_worker: Option<tokio::task::JoinHandle<()>>,
    reflow_receiver: Option<
        mpsc::Receiver<(
            u64,
            usize,
            rebook_layout::ReaderStyle,
            Result<rebook_reader::ReaderSession, rebook_reader::ReaderError>,
        )>,
    >,
}
impl Drop for SemanticLayoutState {
    fn drop(&mut self) {
        if let Some(worker) = self.reflow_worker.take() {
            worker.abort();
        }
        if let Some(worker) = self.prepare_worker.take() {
            worker.abort();
        }
        if let Some(worker) = self.worker.take() {
            if let Some(job) = &self.active {
                job.log(
                    "job.cancelled",
                    serde_json::json!({"reason":"reader_state_dropped"}),
                );
            }
            worker.abort();
        }
    }
}
fn overlap(left: &SourceRange, right: &SourceRange) -> bool {
    left.start.spine == right.start.spine
        && (left.start.node == right.start.node
            || left.start.node == right.end.node
            || left.end.node == right.start.node)
}
fn relevant(index: usize, sources: &[SourceRange], demand: &Demand) -> bool {
    demand.iter().any(|(i, ranges)| {
        *i == index
            && sources
                .iter()
                .any(|source| ranges.iter().any(|range| overlap(source, range)))
    })
}
fn canonical(mut demand: Demand) -> Demand {
    for (_, ranges) in &mut demand {
        for range in ranges.iter_mut() {
            range.start.text_offset = 0;
            range.end.text_offset = 0;
        }
        ranges.dedup();
    }
    demand
}

// Linked endnotes live outside the visible chapter. They must not wait behind
// every body batch while their original text is already visible in a popup.
fn next_translation_section(
    indices: impl IntoIterator<Item = usize>,
    visible: &Demand,
) -> Option<usize> {
    indices
        .into_iter()
        .min_by_key(|index| visible.iter().any(|(i, _)| i == index))
}

fn demanded_sources(
    block: &rebook_publication::Block,
    visible: &[SourceRange],
) -> Vec<SourceRange> {
    let mut sources = block_ranges(block);
    // A Notes section is a container, not one atomic paragraph. A linked note
    // must not promote all other endnotes into translation dependencies.
    if matches!(block, rebook_publication::Block::Note(note) if note.kind == rebook_publication::NoteBlockKind::Section)
    {
        sources.retain(|source| visible.iter().any(|range| overlap(source, range)));
    }
    sources
}
impl DesktopReader {
    pub(super) fn current_content_request_ranges(
        &mut self,
    ) -> Result<Demand, rebook_reader::ReaderError> {
        if self.translation.enabled {
            return self.current_translation_ranges();
        }
        let Some((layout, viewport)) = self.scroll_section.as_ref().zip(self.scroll_viewport)
            .filter(|_| self.is_scroll_mode())
        else {
            return self.reader.current_visible_content_sources();
        };
        let height = viewport.size.y;
        let top = viewport.offset_y - self.scroll_content_padding(height);
        let identity = std::sync::Arc::downgrade(layout);
        if let Some(cached) = &self.semantic_layout.visible_scroll_sources
            && cached.layout.ptr_eq(&identity)
            && cached.top == top
            && cached.height == height
        {
            return Ok(cached.ranges.clone());
        }

        let ranges: Demand = layout
            .pages
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                if layout.page_tops[i] + layout.page_heights[i] <= top
                    || layout.page_tops[i] >= top + height
                {
                    return None;
                }
                let local_top = top - layout.page_tops[i] + layout.page_origins[i];
                let ranges = entry.page.visible_content_sources(local_top, local_top + height);
                (!ranges.is_empty()).then_some((entry.position.section_index, ranges))
            })
            .collect();
        self.semantic_layout.visible_scroll_sources = Some(VisibleScrollSources {
            layout: identity,
            top,
            height,
            ranges: ranges.clone(),
        });
        Ok(ranges)
    }

    fn stage_semantic_group(&mut self, mut group: Group) {
        let mut results = Vec::new();
        if let Some(result) = group.result.take() {
            results.push(result);
        }
        loop {
            let previous = self.semantic_layout.groups.iter().position(|other| {
                other.index == group.index
                    && other.hash == group.hash
                    && other.range.start < group.range.end
                    && group.range.start < other.range.end
            });
            let Some(position) = previous else {
                break;
            };
            let other = self.semantic_layout.groups.remove(position);
            group.range =
                other.range.start.min(group.range.start)..other.range.end.max(group.range.end);
            group.sources.extend(other.sources);
            if let Some(result) = other.result {
                results.push(result);
            }
        }
        if let Some(original) = self.semantic_layout.originals.get(&group.index) {
            group.result = Some(crate::plugins::semantic_layout::merge_recognition(
                original,
                group.range.clone(),
                results,
            ));
        } else {
            group.result = results.into_iter().next();
        }
        self.semantic_layout.groups.push(group);
    }
    fn cancel_semantic_request(&mut self, reason: &str) {
        if let Some(job) = &self.semantic_layout.active {
            job.log(
                "job.cancelled",
                serde_json::json!({
                    "reason":reason, "demand":self.semantic_layout.demand,
                    "expanded_demand":self.semantic_layout.expanded,
                    "revision":self.semantic_layout.revision,
                    "current_revision":self.rewrite_source.revision()
                }),
            );
        }
        if let Some(worker) = self.semantic_layout.worker.take() {
            worker.abort();
        }
        self.semantic_layout.active = None;
        self.semantic_layout.receiver = None;
    }

    // Called only after finding visible work that really requires a new request.
    // Going offscreen alone must not discard a request already paid for.
    fn yield_semantic_request_to_visible_work(&mut self, demand: &Demand) -> bool {
        if self.semantic_layout.worker.is_none() {
            return true;
        }
        let Some(job) = &self.semantic_layout.active else {
            return false;
        };
        if relevant(job.index, &job.scope_sources, demand) {
            return false;
        }
        self.cancel_semantic_request("preempted_by_visible_work");
        true
    }
    pub(super) fn invalidate_semantic_plan(&mut self, reason: &str) {
        self.cancel_content_plan(reason);
        self.translation.canonical_titles.clear();
        self.translation.toc_labels.clear();
        self.queue_toc_translation();
    }

    fn cancel_content_plan(&mut self, reason:&str) {
        self.semantic_layout.scheduler.invalidate();
        self.cancel_semantic_request(reason);
        self.semantic_layout.enhancements = Default::default();
        self.cancel_translation_request(reason);
        self.translation.toc_task.cancel();
        self.semantic_layout.reflow_version += 1;
        self.semantic_layout.done.clear();
        self.semantic_layout.originals.clear();
        self.semantic_layout.title_links.clear();
        self.semantic_layout.batch_plans.get_mut().clear();
        self.semantic_layout.hashes.clear();
        self.semantic_layout.inputs.clear();
        self.semantic_layout.prepared_raw = None;
        self.semantic_layout.expanded.clear();
        self.semantic_layout.prepare_receiver = None;
        if let Some(worker) = self.semantic_layout.prepare_worker.take() {
            worker.abort();
        }
        self.semantic_layout.groups.clear();
        self.semantic_layout.translations.clear();
        self.semantic_layout.failed.clear();
        self.semantic_layout.demand.clear();
        self.semantic_layout.settled = None;
    }
    pub(super) fn stage_translation_batch(&mut self, index: usize, batch: Vec<BlockTranslation>) {
        self.semantic_layout.next_poll = None;
        if !batch.is_empty() {
            self.footnote_loader.invalidate_cache();
        }
        for mut translation in batch {
            self.canonicalize_title_translation(index, &mut translation);
            self.semantic_layout.translations.insert(
                (index, translation.block_index, translation.segment_index),
                translation,
            );
        }
    }
    pub(super) fn fail_translation_batch(&mut self, task: &TranslationTask) {
        self.semantic_layout.next_poll = None;
        for block in &task.blocks {
            self.semantic_layout.failed.insert((
                task.section_index,
                block.block_index,
                block.segment_index,
            ));
        }
    }
    fn content_interacting(&self) -> bool {
        self.selection.is_some()
            || self.selection_anchor.is_some()
            || self.focus_selection_anchor.is_some()
            || self.ui.focus_scroll_motion.is_some()
            || self.annotation_note_draft.is_some()
    }
    fn semantic_enabled(&self) -> bool {
        self.plugin_settings.semantic_layout.enabled
            && self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified
            && self.source.book().metadata.layout != RenditionLayout::PrePaginated
    }
    fn sync_content_config(&mut self) -> bool {
        let mut refreshed = false;
        if self.semantic_layout.expert_translation != self.plugin_settings.expert_translation {
            // Preserve completed prose and in-flight request snapshots. Only retry
            // previously failed inputs with the new mode. Disk lookups are configuration-specific.
            self.semantic_layout.expert_translation = self.plugin_settings.expert_translation;
            self.semantic_layout.failed.clear();
        }
        let provider = |id: &str| {
            self.plugin_settings
                .providers
                .iter()
                .find(|provider| provider.id == id)
        };
        // A preference change in an original or fixed layout must not discard
        // staged translations or restart the reader's content pipeline.
        let mut layout = self.plugin_settings.semantic_layout.clone();
        layout.enabled = self.semantic_enabled();
        let semantic = (
            layout,
            provider(&self.plugin_settings.semantic_layout.provider).cloned(),
            provider(&self.plugin_settings.semantic_layout.image_provider).cloned(),
            self.plugin_settings.semantic_layout_endpoint().map_or(
                crate::plugins::semantic_layout::LayoutModelProtocol::Unconfirmed,
                |(provider, model)| crate::plugins::semantic_layout::layout_model_protocol(provider, model),
            ),
            self.plugin_settings.resolved_target_language(
                crate::preferences::AppLanguage::system_translation_target(),
            ),
        );
        let target = self
            .plugin_settings
            .resolved_target_language(crate::preferences::AppLanguage::system_translation_target());
        let translation = (
            self.plugin_settings.translation_model.clone(),
            target.clone(),
            self.plugin_settings.translation_reasoning_effort,
            provider(&self.plugin_settings.translation_provider).cloned(),
        );
        if self.semantic_layout.semantic_config.as_ref() != Some(&semantic) {
            let had_config = self.semantic_layout.semantic_config.is_some();
            self.cancel_semantic_request("semantic_config_changed");
            self.semantic_layout.enhancements = Default::default();
            self.cancel_translation_request("semantic_config_changed");
            self.semantic_layout.translations.clear();
            self.semantic_layout.failed.clear();
            self.semantic_layout.done.clear();
            self.semantic_layout.groups.clear();
            self.semantic_layout.semantic_config = Some(semantic);
            if had_config {
                self.semantic_source.configure_desktop(
                    &crate::plugins::pdf_native::cache_identity(
                        &self.book_id,
                        self.rewrite_source.as_ref(),
                    ),
                    &self.plugin_settings,
                    self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified,
                );
                self.refresh_semantic_layout();
                refreshed = true;
            }
        }
        if self.semantic_layout.translation_config.as_ref() != Some(&translation) {
            self.cancel_translation_request("translation_config_changed");
            self.semantic_layout.translations.clear();
            self.semantic_layout.failed.clear();
            if self.semantic_layout.translation_config.is_some() {
                self.semantic_source.clear_passage_charts();
                self.translation.canonical_titles.clear();
                self.translation.toc_labels.clear();
                self.translation.toc_task.cancel();
            }
            self.semantic_layout.translation_config = Some(translation);
            if let Err(error) = self.translation_source.set_target_language(&target) {
                self.translation.show_error(error, Instant::now());
            }
        }
        refreshed
    }
    pub(super) fn tick_semantic_layout(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) -> Option<Instant> {
        self.poll_cache_delete();
        if self.semantic_layout.deletion.result.is_some(){return None}
        if let Some(source) = &self.media_preview.links {
            source.start(runtime, proxy);
            let ready = source.media_reference_revision();
            if ready != self.media_preview.links_revision {
                let changed = ready > 1 || source.changes_display();
                self.media_preview.links_revision = ready;
                if changed {
                    self.refresh_semantic_layout();
                }
            }
        }
        let revision = self.rewrite_source.revision();
        if self.semantic_layout.revision != revision {
            self.invalidate_semantic_plan("source_revision_changed_at_tick");
            self.semantic_layout.revision = revision;
        }
        if self.sync_content_config() {
            let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
        }
        self.tick_passage_chart(runtime, proxy);
        self.poll_semantic_reflow(runtime, proxy);
        if self.auto_content_paused(){
            return None;
        }
        let semantic = self.semantic_enabled();
        if !self.translation.enabled {
            self.cancel_translation_request("translation_disabled");
        }
        if !semantic {
            self.cancel_semantic_request("semantic_disabled");
            self.semantic_layout.enhancements = Default::default();
        }
        if !semantic && !self.translation.enabled {
            return None;
        }
        let Ok(demand) = self.current_content_request_ranges() else {
            return None;
        };
        let demand = canonical(demand);
        self.semantic_layout
            .scheduler
            .update(demand.clone(), self.content_interacting());
        if demand != self.semantic_layout.demand {
            if let Some(job) = &self.semantic_layout.active {
                job.log(
                    "job.demand_changed",
                    serde_json::json!({
                        "previous":self.semantic_layout.demand, "next":demand,
                        "translation_enabled":self.translation.enabled
                    }),
                );
            }
            self.semantic_layout.next_poll = None;
            self.semantic_layout.demand = demand;
            self.semantic_layout.settled = Some(Instant::now() + SETTLE);
        }
        if let Some((job, result)) = self
            .semantic_layout
            .receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.semantic_layout.next_poll = None;
            job.log(
                "job.received",
                serde_json::json!({"success":result.is_ok()}),
            );
            self.semantic_layout.worker = None;
            self.semantic_layout.active = None;
            self.semantic_layout.receiver = None;
            if result.as_ref().is_err_and(|e| {
                rebook_app_core::reading_ai::failure(
                    rebook_app_core::reading_ai::Kind::Structure,
                    e,
                ) == rebook_app_core::reading_ai::Failure::Interrupted
            }) {
                // Preemption is not a failed recognition or a negative cache entry.
                let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
            } else {
                if let Ok(base) = &result {
                    self.queue_semantic_enhancements(job.clone(), base.clone());
                }
                let result = result.unwrap_or_else(|error| {
                tracing::warn!(%error, "AI layout batch failed; releasing successful translations");
                self.notice_timer.show(
                    &mut self.notice,
                    self.language
                        .text(
                            "AI排版失败，已保留原排版",
                            "AI layout failed; original layout retained",
                        )
                        .into(),
                    Instant::now(),
                );
                empty_recognition(&job.section)
            });
                self.stage_semantic_result(&job, result, true);
            }
        }
        if let Some(deadline) = self.semantic_layout.settled
            && Instant::now() < deadline
        {
            return Some(deadline);
        }
        if let Some(prepared) = self
            .semantic_layout
            .prepare_receiver
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            self.semantic_layout.prepare_worker = None;
            self.semantic_layout.prepare_receiver = None;
            self.semantic_layout.originals = prepared.originals;
            self.semantic_layout.title_links = prepared.title_links;
            *self.semantic_layout.batch_plans.get_mut() = prepared.batch_plans;
            self.semantic_layout.hashes.extend(prepared.hashes);
            self.semantic_layout.inputs.extend(prepared.inputs);
            self.semantic_layout.expanded = prepared.demand;
            self.semantic_layout.prepared_raw = Some(prepared.raw);
            self.semantic_layout.prepared_with_translation = prepared.with_translation;
            self.semantic_layout.next_poll = None;
        }
        if self.semantic_layout.prepared_raw.as_ref() != Some(&self.semantic_layout.demand)
            || self.semantic_layout.prepared_with_translation != self.translation.enabled
        {
            if self.semantic_layout.prepare_worker.is_none() {
                let source = self.semantic_source.original();
                let raw = self.semantic_layout.demand.clone();
                let originals = self.semantic_layout.originals.clone();
                let batch_plans = self.semantic_layout.batch_plans.borrow().clone();
                let toc = self.reader.toc_items().to_vec();
                let fixed = self.source.book().metadata.layout == RenditionLayout::PrePaginated;
                let with_translation = self.translation.enabled;
                let proxy = proxy.clone();
                let (tx, rx) = mpsc::channel();
                self.semantic_layout.prepare_receiver = Some(rx);
                self.semantic_layout.prepare_worker = Some(runtime.spawn(async move {
                    if let Ok(prepared) = tokio::task::spawn_blocking(move || {
                        preparation::prepare_with_plans(
                            source,
                            raw,
                            originals,
                            fixed,
                            with_translation,
                            &toc,
                            batch_plans,
                        )
                    })
                    .await
                    {
                        let _ = tx.send(prepared);
                    }
                    let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
                }));
            }
            return None;
        }
        if let Some(deadline) = self.semantic_layout.next_poll
            && Instant::now() < deadline
        {
            if self.semantic_layout.worker.is_some()
                || self.translation.task.is_pending()
                || !self.semantic_layout.groups.is_empty()
            {
                return Some(deadline);
            }
            return None;
        }
        self.semantic_layout.next_poll = Some(Instant::now() + SETTLE);
        let demand = self.semantic_layout.expanded.clone();
        // Visibility selects a fixed subsection plan, never a moving target range.
        let original = self.semantic_source.original();
        let originals = self.semantic_layout.originals.clone();
        if semantic {
            for batch in self.semantic_batch_plan(&demand) {
                let index = batch.index;
                let Some(section) = originals.get(&index) else {
                    continue;
                };
                let Some(hash) = self.semantic_layout.hashes.get(&index).cloned() else {
                    continue;
                };
                let complete = self.semantic_source.has_current_recognition(index, &hash);
                let visible_sources: Vec<_> = demand
                    .iter()
                    .filter(|(i, _)| *i == index)
                    .flat_map(|(_, ranges)| ranges.iter().cloned())
                    .collect();
                let mut pending = false;
                for block in batch.target.clone() {
                    let done = self.semantic_layout.done.get(&(index, block)) == Some(&hash);
                    if done
                        && !self
                            .semantic_layout
                            .translations
                            .keys()
                            .any(|(i, b, _)| *i == index && *b == block)
                    {
                        continue;
                    }
                    if !done
                        && !complete
                        && needs_recognition(section, block..block + 1)
                        && self.plugin_settings.semantic_layout_endpoint().is_ok()
                    {
                        pending = true;
                        continue;
                    }
                    self.semantic_layout
                        .done
                        .insert((index, block), hash.clone());
                    if !self
                        .semantic_layout
                        .groups
                        .iter()
                        .any(|g| g.index == index && g.range.contains(&block))
                    {
                        self.semantic_layout.groups.push(Group {
                            index,
                            range: block..block + 1,
                            sources: demanded_sources(&section.blocks[block], &visible_sources),
                            hash: hash.clone(),
                            result: None,
                        });
                    }
                }
                if !pending {
                    continue;
                }
                if !self.yield_semantic_request_to_visible_work(&demand) {
                    continue;
                }
                let start = batch.target.start;
                let end = batch.target.end;
                let lo = batch.context.start;
                let hi = batch.context.end;
                let Ok((provider, model)) = self.plugin_settings.semantic_layout_endpoint() else {
                    continue;
                };
                static NEXT_JOB: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(1);
                let job = Job {
                    id: format!(
                        "{}-{}-{}",
                        std::process::id(),
                        chrono::Utc::now().timestamp_millis(),
                        NEXT_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    ),
                    started: Instant::now(),
                    provider: provider.clone(),
                    model: model.to_owned(),
                    index,
                    offset: lo,
                    target: start - lo..end - lo,
                    section: scope_section(section, lo..hi),
                    hash,
                    scope_sources: section.blocks[batch.subsection.clone()]
                        .iter()
                        .flat_map(block_ranges)
                        .collect(),
                };
                job.log(
                    "job.scheduled",
                    serde_json::json!({
                        "demand":demand, "raw_demand":self.semantic_layout.demand,
                        "revision":self.semantic_layout.revision,
                        "translation_enabled":self.translation.enabled,
                        "subsection":[batch.subsection.start,batch.subsection.end],
                        "visible_batch":batch.visible
                    }),
                );
                let active = job.clone();
                let settings = self.plugin_settings.clone();
                let book = crate::plugins::pdf_native::cache_identity(
                    &self.book_id,
                    self.rewrite_source.as_ref(),
                );
                let source = original.clone();
                let proxy = proxy.clone();
                let (tx, rx) = mpsc::channel();
                log_scope(&settings, index, start, end, !batch.visible);
                self.semantic_layout.active = Some(active);
                self.semantic_layout.receiver = Some(rx);
                let job_id = job.id.clone();
                let scheduler = self.semantic_layout.scheduler.clone();
                let task = rebook_app_core::reading_ai::Task {
                    key: serde_json::json!([
                        "structure",
                        book,
                        job.index,
                        job.offset,
                        job.target.start,
                        job.target.end,
                        job.hash,
                        rebook_app_core::plugins::semantic_layout::configuration_key(
                            &book, &settings
                        )
                    ])
                    .to_string(),
                    kind: rebook_app_core::reading_ai::Kind::Structure,
                    section: job.index,
                    sources: job.section.blocks[job.target.clone()]
                        .iter()
                        .flat_map(block_ranges)
                        .collect(),
                    prefetch: !batch.visible,
                };
                self.semantic_layout.worker = Some(runtime.spawn(
                    rebook_app_core::reading_cache::scoped(self.semantic_source.ticket(),crate::plugins::semantic_layout::with_job(job_id, async move {
                        let result = scheduler
                            .run(
                                task,
                                &Default::default(),
                                recognize_visible(
                                    &job.section,
                                    job.target.clone(),
                                    &book,
                                    &settings,
                                    source.as_ref(),
                                ),
                            )
                            .await;
                        job.log(
                            "job.finished",
                            serde_json::json!({"success":result.is_ok()}),
                        );
                        let _ = tx.send((job, result));
                        let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
                    })),
                ));
                break;
            }
        }
        let mut wanted = demand.clone();
        for group in &self.semantic_layout.groups {
            if relevant(group.index, &group.sources, &demand) {
                wanted.push((group.index, group.sources.clone()));
            }
        }
        let mut missing = Vec::new();
        for (index, ranges) in wanted.iter().filter(|_| self.translation.enabled) {
            if let Ok(inputs) = self.missing_prepared(*index, ranges) {
                for input in inputs {
                    let key = (*index, input.block_index, input.segment_index);
                    if !missing.iter().any(|(existing, _)| *existing == key) {
                        missing.push((key, input));
                    }
                }
            }
        }
        let reused = missing
            .iter()
            .filter_map(|((index, _, _), input)| {
                self.reuse_title_translation(*index, input)
                    .map(|translation| (*index, translation))
            })
            .collect::<Vec<_>>();
        for (index, translation) in reused {
            self.stage_translation_batch(index, vec![translation]);
        }
        if self.translation.enabled && self.plugin_settings.translation_endpoint().is_ok() {
            let available = missing
                .iter()
                .filter(|(key, _)| {
                    !self.semantic_layout.translations.contains_key(key)
                        && !self.semantic_layout.failed.contains(key)
                        && (rebook_app_core::reading_ai::Flow {
                            structure: semantic,
                            translation: self.translation.enabled,
                        })
                        .translation_ready(self.translation_semantics_ready(key.0, key.1))
                })
                .collect::<Vec<_>>();
            if let Some(index) = next_translation_section(
                available.iter().map(|(key, _)| key.0),
                &self.semantic_layout.demand,
            ) {
                let inputs = available
                    .into_iter()
                    .filter(|(key, _)| key.0 == index)
                    .map(|(_, input)| input.clone())
                    .collect::<Vec<_>>();
                // Avoid sending a standalone LLM request for a single heading while
                // adjacent body blocks in the same section are still awaiting AI layout.
                let lone_heading_waiting_on_layout = semantic
                    && inputs.len() == 1
                    && self
                        .semantic_layout
                        .originals
                        .get(&index)
                        .and_then(|section| section.blocks.get(inputs[0].block_index))
                        .is_some_and(|block| {
                            matches!(block, rebook_publication::Block::Text(t) if t.kind.is_heading())
                        })
                    && missing
                        .iter()
                        .any(|(key, _)| key.0 == index && !self.translation_semantics_ready(key.0, key.1));
                if lone_heading_waiting_on_layout {
                    if self.commit_ready_content(&demand, semantic) {
                        let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
                    }
                    return None;
                }
                let focused_blocks: Vec<usize> = self
                    .focus_units
                    .get(self.focus_unit_index)
                    .and_then(|unit| {
                        let section = self.semantic_layout.originals.get(&index)?;
                        Some(
                            section
                                .blocks
                                .iter()
                                .enumerate()
                                .filter(|(_, block)| {
                                    crate::plugins::semantic_layout::block_ranges(block)
                                        .into_iter()
                                        .any(|r| {
                                            unit.structure_ranges.iter().any(|f| {
                                                rebook_app_core::reading_ai::overlap(&r, f)
                                            })
                                        })
                                })
                                .map(|(bi, _)| bi)
                                .collect(),
                        )
                    })
                    .unwrap_or_default();
                let visible_blocks: Vec<usize> = inputs.iter().map(|i| i.block_index).collect();
                let inputs = rebook_app_core::reading_ai::order_translation_inputs(
                    inputs,
                    &focused_blocks,
                    &visible_blocks,
                );
                if let Some(blocks) = crate::plugins::translation_batches(
                    inputs,
                    rebook_app_core::reading_ai::TRANSLATION_BATCH_CHARS,
                )
                .into_iter()
                .next()
                {
                    if !self.translation_can_start(&missing, !blocks.is_empty()) {
                        if self.commit_ready_content(&demand, semantic) {
                            let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
                        }
                        return None;
                    }
                    let mut settings = self.plugin_settings.clone();
                    settings.target_language = settings.resolved_target_language(
                        crate::preferences::AppLanguage::system_translation_target(),
                    );
                    let id = self.translation.task.begin(TranslationTask {
                        section_index: index,
                        settings,
                        blocks,
                    });
                    if let Some(task) = self.translation.task.active() {
                        translation_task_event(
                            task,
                            id,
                            "translation.scheduled",
                            serde_json::json!({"demand":demand}),
                        );
                    }
                }
            }
        }
        if semantic {
            self.tick_semantic_enhancements(runtime, proxy, &demand);
        }
        let content_changed = self.commit_ready_content(&demand, semantic);
        let snapshots_changed = self.refresh_changed_translation_inputs(content_changed);
        if content_changed || snapshots_changed {
            let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
        }
        None
    }

    pub(super) fn cancel_translation_request(&mut self, reason: &str) {
        if let (Some(id), Some(task)) = (
            self.translation.task.active_id(),
            self.translation.task.active(),
        ) {
            translation_task_event(
                task,
                id,
                "translation.cancelled",
                serde_json::json!({
                    "reason":reason,"demand":self.semantic_layout.demand
                }),
            );
        }
        self.translation.task.cancel();
    }

    fn refresh_changed_translation_inputs(&mut self, already_refreshed: bool) -> bool {
        let revision = self.translation_source.prepared_revision();
        if revision == self.semantic_layout.translation_input_revision {
            return false;
        }
        self.semantic_layout.translation_input_revision = revision;
        if !already_refreshed {
            self.refresh_semantic_layout();
        }
        true
    }

    fn translation_can_start(
        &mut self,
        missing: &[(Key, crate::plugins::TranslationBlockInput)],
        replacement_ready: bool,
    ) -> bool {
        if !replacement_ready {
            return false;
        }
        if let Some(task) = self.translation.task.active() {
            if task.blocks.iter().any(|input| {
                missing.iter().any(|(key, _)| {
                    *key == (task.section_index, input.block_index, input.segment_index)
                })
            }) {
                return false;
            }
            self.cancel_translation_request("preempted_by_ready_translation");
        }
        true
    }

    fn missing_prepared(
        &self,
        index: usize,
        ranges: &[SourceRange],
    ) -> Result<Vec<crate::plugins::TranslationBlockInput>, String> {
        let inputs = self
            .semantic_layout
            .inputs
            .get(&index)
            .ok_or_else(|| "content snapshot pending".to_owned())?;
        // Restore structural snapshots for cached translations as well as new requests.
        // Filtering cache hits before this step loses the formula IDs on reopening.
        let mut prepared = crate::plugins::TranslationBookSource::inputs_for_ranges(inputs, ranges);
        if (self.semantic_enabled()
            || self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified)
            && let Some(original) = self.semantic_layout.originals.get(&index)
            && let Some(hash) = self.semantic_layout.hashes.get(&index)
        {
            for (input, _) in &mut prepared {
                if self.semantic_enabled()
                    && !self.translation_semantics_ready(index, input.block_index)
                {
                    continue;
                }
                let mut section = scope_section(original, input.block_index..input.block_index + 1);
                self.semantic_source
                    .prepare_citation_input(index, hash, &mut section);
                for group in self
                    .semantic_layout
                    .groups
                    .iter()
                    .filter(|group| group.index == index && group.hash == *hash)
                {
                    if let Some(result) = &group.result {
                        crate::plugins::semantic_layout::apply_translation_citations(
                            &mut section,
                            result,
                        );
                    }
                }
                self.translation_source.remember_translation_input(
                    index,
                    input.block_index,
                    &original.blocks[input.block_index],
                    &section.blocks[0],
                );
                if let Some((prepared, _)) = crate::plugins::prepare_translation_inputs(
                    &section,
                    self.source.book().metadata.layout == RenditionLayout::PrePaginated,
                )
                .into_iter()
                .find(|(prepared, _)| prepared.segment_index == input.segment_index)
                {
                    input.text = prepared.text;
                }
            }
            if self.semantic_enabled() {
                for (block_index, raw) in original.blocks.iter().enumerate().filter(|(_, block)| {
                    matches!(
                        block,
                        rebook_publication::Block::Image(_) | rebook_publication::Block::Figure(_)
                    )
                }) {
                    if !self.translation_semantics_ready(index, block_index)
                        || !block_ranges(raw).iter().any(|source| {
                            ranges.iter().any(|range| {
                                source.start.spine == range.start.spine
                                    && (source.start.node == range.start.node
                                        || source.start.node == range.end.node)
                            })
                        })
                    {
                        continue;
                    }
                    let mut scope = scope_section(original, block_index..block_index + 1);
                    self.semantic_source
                        .prepare_citation_input(index, hash, &mut scope);
                    for group in self
                        .semantic_layout
                        .groups
                        .iter()
                        .filter(|group| group.index == index && group.hash == *hash)
                    {
                        if let Some(result) = &group.result {
                            crate::plugins::semantic_layout::apply_translation_citations(
                                &mut scope, result,
                            );
                        }
                    }
                    let converted = scope.blocks.iter().any(|block| match block {
                        rebook_publication::Block::Table(_) => true,
                        rebook_publication::Block::Figure(figure) => figure
                            .body
                            .iter()
                            .any(|block| matches!(block, rebook_publication::Block::Table(_))),
                        _ => false,
                    });
                    if !converted {
                        continue;
                    }
                    self.translation_source.remember_translation_input(
                        index,
                        block_index,
                        raw,
                        &scope.blocks[0],
                    );
                    prepared.retain(|(input, _)| input.block_index != block_index);
                    for (mut input, range) in
                        crate::plugins::prepare_translation_inputs(&scope, false)
                    {
                        input.block_index = block_index;
                        prepared.push((input, range));
                    }
                }
            }
        }
        self.translation_source
            .untranslated_prepared(index, &prepared, ranges)
    }

    pub(super) fn translation_cache_inputs(
        &self,
        index: usize,
    ) -> Option<Vec<crate::plugins::TranslationBlockInput>> {
        let mut prepared: Vec<crate::plugins::TranslationBlockInput> = self
            .semantic_layout
            .inputs
            .get(&index)
            .map(|inputs| inputs.iter().map(|(input, _)| input.clone()).collect())
            .unwrap_or_default();
        if (self.semantic_enabled()
            || self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified)
            && let Some(original) = self.semantic_layout.originals.get(&index)
            && let Some(hash) = self.semantic_layout.hashes.get(&index)
        {
            let pre_paginated = self.source.book().metadata.layout == RenditionLayout::PrePaginated;
            for input in &mut prepared {
                if self.semantic_enabled()
                    && !self.translation_semantics_ready(index, input.block_index)
                {
                    continue;
                }
                let mut section = scope_section(original, input.block_index..input.block_index + 1);
                self.semantic_source
                    .prepare_citation_input(index, hash, &mut section);
                for group in self
                    .semantic_layout
                    .groups
                    .iter()
                    .filter(|group| group.index == index && group.hash == *hash)
                {
                    if let Some(result) = &group.result {
                        crate::plugins::semantic_layout::apply_translation_citations(
                            &mut section,
                            result,
                        );
                    }
                }
                if let Some((updated, _)) =
                    crate::plugins::prepare_translation_inputs(&section, pre_paginated)
                        .into_iter()
                        .find(|(updated, _)| updated.segment_index == input.segment_index)
                {
                    input.text = updated.text;
                }
            }
            if self.semantic_enabled() {
                for (block_index, _) in original.blocks.iter().enumerate().filter(|(_, block)| {
                    matches!(
                        block,
                        rebook_publication::Block::Image(_) | rebook_publication::Block::Figure(_)
                    )
                }) {
                    if !self.translation_semantics_ready(index, block_index) {
                        continue;
                    }
                    let mut scope = scope_section(original, block_index..block_index + 1);
                    self.semantic_source
                        .prepare_citation_input(index, hash, &mut scope);
                    for group in self
                        .semantic_layout
                        .groups
                        .iter()
                        .filter(|group| group.index == index && group.hash == *hash)
                    {
                        if let Some(result) = &group.result {
                            crate::plugins::semantic_layout::apply_translation_citations(
                                &mut scope, result,
                            );
                        }
                    }
                    let converted = scope.blocks.iter().any(|block| match block {
                        rebook_publication::Block::Table(_) => true,
                        rebook_publication::Block::Figure(figure) => figure
                            .body
                            .iter()
                            .any(|block| matches!(block, rebook_publication::Block::Table(_))),
                        _ => false,
                    });
                    if !converted {
                        continue;
                    }
                    prepared.retain(|input| input.block_index != block_index);
                    for (mut input, _) in crate::plugins::prepare_translation_inputs(&scope, false) {
                        input.block_index = block_index;
                        prepared.push(input);
                    }
                }
            }
        }
        if prepared.is_empty() {
            return None;
        }
        Some(prepared)
    }

    fn translation_semantics_ready(&self, index: usize, block: usize) -> bool {
        self.semantic_layout.hashes.get(&index).is_some_and(|hash| {
            self.semantic_layout.done.get(&(index, block)) == Some(hash)
                || self.semantic_source.has_recognition(index, hash)
        })
    }

    fn commit_ready_content(&mut self, demand: &Demand, semantic: bool) -> bool {
        let revision = self.rewrite_source.revision();
        if revision != self.semantic_layout.revision {
            self.invalidate_semantic_plan("source_revision_changed_at_commit");
            self.semantic_layout.revision = revision;
            return false;
        }
        if !self.content_interacting() && self.semantic_layout.reflow_worker.is_none() {
            let mut changed = false;
            let mut retained = Vec::new();
            for mut group in std::mem::take(&mut self.semantic_layout.groups) {
                if !relevant(group.index, &group.sources, demand) {
                    retained.push(group);
                    continue;
                }
                let needed = if self.translation.enabled {
                    self.missing_prepared(group.index, &group.sources)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let ready = (rebook_app_core::reading_ai::Flow {
                    structure: semantic,
                    translation: self.translation.enabled
                        && self.plugin_settings.translation_endpoint().is_ok(),
                })
                .presentation_ready(needed.iter().all(|input| {
                    let key = (group.index, input.block_index, input.segment_index);
                    self.semantic_layout.translations.contains_key(&key)
                        || self.semantic_layout.failed.contains(&key)
                }));
                if !ready {
                    retained.push(group);
                    continue;
                }
                if self.semantic_layout.hashes.get(&group.index) != Some(&group.hash) {
                    continue;
                }
                let has_translations = needed.iter().any(|input| {
                    self.semantic_layout.translations.contains_key(&(
                        group.index,
                        input.block_index,
                        input.segment_index,
                    ))
                });
                let has_semantic = group
                    .result
                    .as_ref()
                    .is_some_and(|result| result.has_annotations());
                if !has_translations && !has_semantic {
                    continue;
                }
                let mut committed_translations = false;
                let committed = self.semantic_source.try_commit_together(|| {
                    // Do not consume staged content until the transaction is acquired.
                    let translations = needed
                        .iter()
                        .filter_map(|input| {
                            self.semantic_layout.translations.remove(&(
                                group.index,
                                input.block_index,
                                input.segment_index,
                            ))
                        })
                        .collect::<Vec<_>>();
                    if !translations.is_empty() {
                        let _ = self
                            .translation_source
                            .store_batch(group.index, &translations);
                        changed = true;
                        committed_translations = true;
                    }
                    if let Some(result) = group.result.take() {
                        changed |= self.semantic_source.install_prepared_scope(
                            group.index,
                            &self.semantic_layout.originals[&group.index],
                            &group.hash,
                            group.range.clone(),
                            result,
                        );
                    }
                });
                if committed_translations {
                    self.footnote_loader.invalidate_cache();
                }
                if committed.is_none() {
                    retained.push(group);
                }
            }
            self.semantic_layout.groups = retained;
            // With AI disabled, each finished paragraph can publish immediately.
            if !semantic {
                let staged = std::mem::take(&mut self.semantic_layout.translations);
                for ((index, _, _), translation) in staged {
                    let _ = self.translation_source.store_batch(index, &[translation]);
                    changed = true;
                }
            }
            if changed {
                self.refresh_semantic_layout();
            }
            return changed;
        }
        false
    }
    pub(super) fn refresh_semantic_layout(&mut self) {
        self.media_preview.invalidate_content();
        self.refresh_preview_formula_notes();
        self.semantic_layout.reflow_version += 1;
        self.semantic_layout.reflow_dirty = true;
    }

    pub(super) fn request_viewport_reflow(&mut self, viewport: rebook_layout::LayoutViewport) {
        if !self.is_focus_mode() && !self.is_scroll_mode()
            && self.semantic_layout.paginated_anchor.is_none()
        {
            self.semantic_layout.paginated_anchor = self.reader.paginated_text_start();
        }
        let previous = self
            .semantic_layout
            .pending_viewport
            .unwrap_or(self.reader.viewport());
        // Large jumps (maximize/restore) and DPI changes bypass the drag settle
        // delay. Small continuous changes retain one body until dragging pauses.
        self.semantic_layout.viewport_reflow_at = (previous.raster_scale == viewport.raster_scale
            && previous.width.abs_diff(viewport.width) < 160
            && previous.height.abs_diff(viewport.height) < 160)
            .then(|| Instant::now() + VIEWPORT_SETTLE);
        self.semantic_layout.pending_viewport = Some(viewport);
        self.refresh_semantic_layout();
    }

    fn reflow_source_range(&self) -> Option<SourceRange> {
        self.semantic_layout.presentation_anchor.clone()
            .or_else(|| {
                if !self.is_focus_mode() && self.is_scroll_mode() {
                    self.semantic_layout.viewport_anchor.as_ref().map(|anchor| anchor.range.clone())
                } else {
                    self.semantic_layout.paginated_anchor.as_ref().map(|start| start.anchor.clone())
                        .or_else(|| {
                            (self.semantic_layout.pending_viewport.is_some() && !self.is_focus_mode())
                                .then(|| self.reader.current_page().source_range_nearest_y(0.0)).flatten()
                        })
                }
            })
            .or_else(|| self.progress_source_range())
    }

    pub(super) fn rebase_classic_scroll_reflow(&mut self) {
        self.cancel_chat_selection_reflow();
        self.semantic_layout.viewport_anchor = self.capture_classic_reflow_anchor();
        // Let active scrolling finish before replacing its layout/scroll state.
        self.semantic_layout.viewport_reflow_at = Some(Instant::now() + VIEWPORT_SETTLE);
    }

    pub(super) fn mark_chat_selection(&mut self, ranges: &[SourceRange]) {
        let opening = self.ui.assistant_panel.is_none()
            || self.semantic_layout.chat_selection_reflow.is_some();
        self.focused_mark = Some(FocusedMark {
            ranges: ranges.to_vec(),
            kind: FocusedMarkKind::ChatSelection,
        });
        if opening && !ranges.is_empty() {
            let screen_top = (|| {
                let viewport = self.scroll_viewport?;
                let (top, _) = self.scroll_section.as_ref()?.selected_text_bounds(ranges)?;
                Some(top - viewport.offset_y)
            })();
            self.semantic_layout.chat_selection_reflow = Some(ChatSelectionReflow {
                screen_top,
                installed: false,
            });
            if self.semantic_layout.pending_viewport.is_some() {
                self.refresh_semantic_layout();
            }
        }
    }

    fn chat_selection_ranges(&self) -> Option<&[SourceRange]> {
        self.focused_mark.as_ref()
            .filter(|mark| mark.kind == FocusedMarkKind::ChatSelection)
            .map(|mark| mark.ranges.as_slice())
    }

    fn pending_chat_selection_ranges(&self) -> Option<&[SourceRange]> {
        self.semantic_layout.pending_viewport?;
        self.semantic_layout.chat_selection_reflow.as_ref()?;
        if self.semantic_layout.presentation_anchor.is_some() {
            return None;
        }
        self.chat_selection_ranges()
    }

    pub(super) fn clear_chat_selection(&mut self) {
        self.cancel_chat_selection_reflow();
        if self.chat_selection_ranges().is_some() {
            self.focused_mark = None;
            self.bump_scene_revision();
        }
    }

    pub(super) fn cancel_chat_selection_reflow(&mut self) {
        if self.semantic_layout.chat_selection_reflow.take().is_some()
            && self.semantic_layout.pending_viewport.is_some()
        {
            self.refresh_semantic_layout();
        }
    }

    pub(super) fn chat_selection_scroll_offset(
        &self,
        layout: &ScrollSectionLayout,
        height: f32,
    ) -> Option<f32> {
        let anchor = self.semantic_layout.chat_selection_reflow.as_ref()?;
        if !anchor.installed || self.semantic_layout.pending_viewport.is_some() {
            return None;
        }
        let (top, bottom) = layout.selected_text_bounds(self.chat_selection_ranges()?)?;
        let preferred = top - anchor.screen_top.unwrap_or_default();
        let offset = if bottom - top <= height {
            preferred.clamp(bottom - height, top)
        } else {
            top
        };
        Some(offset.clamp(0.0, (layout.content_height - height).max(0.0)))
    }

    fn prepare_reflow(
        &self,
    ) -> impl FnOnce() -> Result<rebook_reader::ReaderSession, rebook_reader::ReaderError> + use<> {
        let mut request = self.reader.prepare_resize_request(
            self.semantic_layout.pending_viewport.unwrap_or(self.reader.viewport()),
            self.reflow_source_range(),
        );
        let selection = self.pending_chat_selection_ranges()
            .filter(|_| !self.is_scroll_mode())
            .map(<[SourceRange]>::to_vec);
        if selection.is_none() && self.semantic_layout.presentation_anchor.is_none()
            && let Some(start) = &self.semantic_layout.paginated_anchor
        {
            request = request.with_page_text_start(start.clone());
        }
        move || {
            let mut prepared = request.prepare()?;
            if let Some(ranges) = selection {
                prepared.reveal_selected_text(&ranges)?;
            }
            Ok(prepared)
        }
    }

    fn poll_semantic_reflow(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if (self.content_interacting() && !self.semantic_layout.deletion.refreshing) || self.semantic_layout.viewport_reflow_at
            .is_some_and(|at| at > Instant::now())
        {
            return;
        }
        if let Some((version, unit, style, result)) = self
            .semantic_layout
            .reflow_receiver
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok())
        {
            self.semantic_layout.reflow_worker = None;
            self.semantic_layout.reflow_receiver = None;
            if self.adopt_semantic_reflow(runtime, version, unit, style, result) {
                let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
            }
        }
        if self.semantic_layout.reflow_dirty && self.semantic_layout.reflow_worker.is_none() {
            self.semantic_layout.viewport_reflow_at = None;
            self.semantic_layout.reflow_dirty = false;
            let version = self.semantic_layout.reflow_version;
            let unit = self.reader.reading_unit_location().index;
            let style = self.reader.style();
            let prepare = self.prepare_reflow();
            let proxy = proxy.clone();
            let (tx, rx) = mpsc::channel();
            self.semantic_layout.reflow_receiver = Some(rx);
            self.semantic_layout.reflow_worker = Some(runtime.spawn(async move {
                let result = tokio::task::spawn_blocking(prepare)
                    .await
                    .unwrap_or_else(|error| {
                        Err(rebook_reader::ReaderError::Publication(
                            rebook_publication::PublicationError::InvalidPublication(
                                error.to_string(),
                            ),
                        ))
                    });
                let _ = tx.send((version, unit, style, result));
                let _ = proxy.send_event(UserEvent::RepaintAfter(Duration::ZERO));
            }));
        }
    }

    fn adopt_semantic_reflow(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        version: u64,
        unit: usize,
        style: rebook_layout::ReaderStyle,
        result: Result<rebook_reader::ReaderSession, rebook_reader::ReaderError>,
    ) -> bool {
        match result {
            Ok(mut prepared)
                if (version == self.semantic_layout.reflow_version
                    || self.semantic_layout.pending_viewport.is_some())
                    && unit == self.reader.reading_unit_location().index
                    && style == self.reader.style()
                    && prepared.viewport()
                        == self
                            .semantic_layout
                            .pending_viewport
                            .unwrap_or(self.reader.viewport()) =>
            {
                let scroll_source = self.reflow_source_range()
                    .or_else(|| self.reader.current_locator().source);
                let chat_selection = self.pending_chat_selection_ranges().is_some();
                let chat_spread_prepared = chat_selection && !self.is_scroll_mode();
                let viewport_resize = self.semantic_layout.pending_viewport.is_some();
                if !chat_spread_prepared
                    && !viewport_resize
                    && scroll_source
                        .as_ref()
                        .is_some_and(|range| !prepared.restore_cached_anchor(&range.start))
                    // AI-only text can disappear. Accept the prepared source location
                    // instead of continuously paginating an anchor that no longer exists.
                    && !self.semantic_layout.deletion.refreshing
                {
                    runtime.spawn_blocking(move || drop(prepared));
                    self.semantic_layout.reflow_dirty = true;
                } else {
                    if !chat_spread_prepared
                        && viewport_resize
                        && let Some(range) = scroll_source.as_ref()
                    {
                        let _ = prepared.restore_cached_anchor(&range.start);
                    }
                    let presentation_anchor = self.semantic_layout.presentation_anchor.take();
                    let viewport_changed = self.semantic_layout.pending_viewport.take().is_some();
                    if chat_selection
                        && let Some(anchor) = &mut self.semantic_layout.chat_selection_reflow
                    {
                        anchor.installed = true;
                    }
                    self.semantic_layout.viewport_reflow_at = None;
                    let anchor = self.semantic_layout.viewport_anchor.take().or_else(|| {
                        self.capture_reflow_anchor(super::FocusReflowKind::DocumentLayout)
                    });
                    let old = std::mem::replace(&mut self.reader, prepared);
                    runtime.spawn_blocking(move || drop(old));
                    self.apply_snapshot(
                        self.reader.snapshot(),
                        if viewport_changed {
                            SnapshotEffects::viewport_change()
                        } else {
                            SnapshotEffects::static_content_change()
                        },
                    );
                    if let Some(source) = presentation_anchor {
                        self.focus_anchor = Some(source.start);
                        self.focus_reflow_anchor = None;
                        self.invalidate_focus_units();
                    } else {
                        self.focus_reflow_anchor = anchor;
                    }
                    if self.is_scroll_mode() && !self.is_focus_mode() {
                        self.scroll_target_source = scroll_source;
                    }
                    self.cache_reflow_finished(true);
                    return true;
                }
            }
            Ok(prepared) => {
                runtime.spawn_blocking(move || drop(prepared));
                self.semantic_layout.reflow_dirty = true;
            }
            Err(error) => {
                if version==self.semantic_layout.reflow_version {self.cache_reflow_finished(false);}
                tracing::warn!(%error, "background semantic reflow failed");
                if version != self.semantic_layout.reflow_version {
                    self.semantic_layout.reflow_dirty = true;
                } else if self.semantic_layout.pending_viewport.is_some() {
                    // Keep the failed target so every paint doesn't retry it.
                    // A new viewport or explicit content refresh can retry.
                    self.error = Some(format!(
                        "{}: {error}",
                        self.language
                            .text("版式重排失败", "Unable to update layout")
                    ));
                    return true;
                }
            }
        }
        false
    }

    #[cfg(test)]
    fn refresh_semantic_layout_sync(&mut self) {
        let scroll_source = self.progress_source_range();
        let focus_reflow_anchor =
            self.capture_focus_reflow_anchor(super::FocusReflowKind::DocumentLayout);
        match self.reader.refresh_source() {
            Ok(snapshot) => {
                self.apply_snapshot(snapshot, SnapshotEffects::static_content_change());
                self.focus_reflow_anchor = focus_reflow_anchor;
                if self.is_scroll_mode() && !self.is_focus_mode() {
                    self.scroll_target_source = scroll_source;
                }
            }
            Err(error) => tracing::warn!(%error, "failed to refresh semantic layout"),
        }
    }
}

#[cfg(test)]
pub(in crate::reader) mod tests;

pub(super) fn translation_task_event(
    task: &TranslationTask,
    id: u64,
    event: &str,
    mut details: serde_json::Value,
) {
    if let Ok((provider, model)) = task.settings.translation_endpoint() {
        details["task_id"] = serde_json::json!(id);
        details["process_id"] = serde_json::json!(std::process::id());
        details["section_index"] = serde_json::json!(task.section_index);
        details["blocks"] = serde_json::json!(
            task.blocks
                .iter()
                .map(|b| (b.block_index, b.segment_index))
                .collect::<Vec<_>>()
        );
        crate::plugins::semantic_layout::translation_event(provider, model, event, details);
    }
}
