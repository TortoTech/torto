use rebook_app_core::reading_text::source_range_for_node;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::async_task::TaskResult;
#[cfg(test)]
use rebook_publication::Block;
use rebook_publication::{BookSource, RenditionLayout, SourceRange};
use rebook_reader::ReaderVisibleTextFragment;

use super::chat_autocomplete::{
    ChatReference, ChatReferenceKind, build_chat_prompt_with_references,
    chat_reference_suggestions, chat_reference_token, insert_chat_reference, parse_chat_citation,
};
use super::{
    AssistantPanel, ChatStreamMessage, ChatStreamingState, ChatTask, ChatTaskMessage,
    DesktopReader, FocusedMark, MarkRetention, PdfMetadataUpdate, PdfOcrTask,
    PdfOcrTaskMessage, PdfOriginalTask, PdfOriginalTaskMessage, PdfTocTask, PdfTocTaskMessage,
    SearchTask, SearchTaskMessage, SidebarTab, SnapshotEffects, TocTranslationTask,
    TocTranslationTaskMessage, TranslationTaskMessage,
};
use crate::platform::UserEvent;
use crate::plugins::{
    BookSearchResult, ChatAnnotationAction, ChatCommand, ChatCommandResolution, ChatReadingContext,
    ChatRequestKind, ChatResponse, ChatRole, ChatSelection, ChatTurn, PDF_PAGE_ANCHOR_PREFIX,
    PdfOcrViewMode, TranslationBlockInput, chat_citation_link, chat_with_book,
    extract_pdf_metadata, recognize_pdf, resolve_chat_command, search_book, section_title,
    set_pdf_ocr_view_mode,
};

/// Clipboard images one paste brings, read before the worker starts.
enum ChatClipboard {
    Pixels(Vec<crate::platform::ClipboardImage>),
    Files(Vec<std::path::PathBuf>),
}

impl DesktopReader {
    pub(super) fn start_pdf_native(&mut self, action: super::PdfNativeAction) {
        if self.format != rebook_formats::BookFormat::Pdf
            || self.pdf_ocr.original_task.is_pending()
            || self.pdf_ocr.task.is_pending()
        {
            return;
        }
        if self.pdf_ocr.native_task.is_pending() {
            if let Some(task) = self.pdf_ocr.native_task.active() {
                task.cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            self.pdf_ocr.native_task.cancel();
            self.pdf_ocr.native_progress.clear();
            return;
        }
        let original = self
            .pdf_ocr_controller
            .as_ref()
            .map_or_else(|| self.source.clone(), |c| c.original_source());
        self.pdf_ocr.native_progress = self
            .language
            .text("正在准备 PDF 文字…", "Preparing PDF text…")
            .into();
        self.pdf_ocr.native_task.begin(super::PdfNativeTask {
            path: self.source_path.clone(),
            book_id: self.book_id.clone(),
            original: original.book().clone(),
            origin: original.table_of_contents_origin(),
            job: uuid::Uuid::new_v4().to_string(),
            action,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    }

    pub(crate) fn complete_pdf_native(&mut self, message: super::PdfNativeTaskMessage) {
        match message {
            super::PdfNativeTaskMessage::Availability {
                book_id,
                job,
                message,
            } => {
                if book_id != self.book_id
                    || self
                        .pdf_ocr
                        .availability_task
                        .in_flight(message.id)
                        .is_none_or(|active| active != &job)
                    || self
                        .pdf_ocr
                        .availability_task
                        .complete(message.id)
                        .is_none()
                {
                    return;
                }
                if self.pdf_ocr.available
                    || self.pdf_ocr.task.is_pending()
                    || self.pdf_ocr.native_task.is_pending()
                    || self.pdf_ocr.original_task.is_pending()
                {
                    return;
                }
                match message.result {
                    Ok(true) => {
                        self.persist_progress();
                        self.reopen_requested = Some(self.source_path.clone());
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, "failed to refresh selected PDF text result")
                    }
                }
            }
            super::PdfNativeTaskMessage::Progress {
                book_id,
                job,
                id,
                page,
                total,
                phase,
            } => {
                if book_id != self.book_id
                    || self
                        .pdf_ocr
                        .native_task
                        .in_flight(id)
                        .is_none_or(|task| task.job != job)
                {
                    return;
                }
                self.pdf_ocr.native_progress = format!(
                    "{} {page}/{total}",
                    if phase == "extract" {
                        self.language.text("提取 PDF 文字", "Extracting PDF text")
                    } else {
                        self.language.text("分析 PDF 版面", "Analyzing PDF layout")
                    }
                );
            }
            super::PdfNativeTaskMessage::Complete {
                book_id,
                job,
                message,
            } => {
                if book_id != self.book_id
                    || self
                        .pdf_ocr
                        .native_task
                        .in_flight(message.id)
                        .is_none_or(|task| task.job != job)
                    || self.pdf_ocr.native_task.complete(message.id).is_none()
                {
                    return;
                }
                self.pdf_ocr.native_progress.clear();
                match message.result {
                    Ok(super::PdfTextResult::NeedsOcr) => {
                        if self.plugin_settings.pdf_ocr_enabled {
                            self.start_pdf_ocr();
                        } else {
                            self.error_timer.show(
                                &mut self.error,
                                self.language
                                    .text(
                                        "请在“设置 → OCR”中启用正文识别",
                                        "Enable PDF text recognition in Settings → OCR",
                                    )
                                    .into(),
                                Instant::now(),
                            );
                        }
                    }
                    Ok(super::PdfTextResult::Ready(stats)) => {
                        if let Some(stats) = &stats {
                            tracing::info!(?stats, "native PDF reflow completed");
                        }
                        self.persist_progress();
                        self.reopen_notice = Some(
                            self.language
                                .text("PDF 文字版式已就绪", "PDF text view is ready")
                                .into(),
                        );
                        self.reopen_requested = Some(self.source_path.clone());
                    }
                    Err(error) => self.error_timer.show(
                        &mut self.error,
                        format!(
                            "{}: {error}",
                            self.language
                                .text("PDF 文字处理失败", "PDF text processing failed")
                        ),
                        Instant::now(),
                    ),
                }
            }
        }
    }
    pub(super) fn attach_current_focus_reference(&mut self) {
        self.sync_focus_chat_session();
        self.chat.references.retain(|reference| {
            !reference.id.starts_with("focus:") && !reference.id.starts_with("selection:")
        });
        if self.selection.is_some()
            && self.focus_selection_anchor.is_some()
            && let Some(selection) = self.selection.clone()
            && let Some(reference) = selection_reference(
                self.source.as_ref(),
                &selection.ranges,
                &selection.text,
                self.language.resolved() == crate::preferences::AppLanguage::English,
            )
        {
            self.chat.references.push(reference);
            self.chat.move_cursor_to_end = true;
            return;
        }
        let Some(unit) = self.focus_units.get(self.focus_unit_index).cloned() else {
            return;
        };
        let section_index = unit.position.section_index;
        let node = unit.range.start.node.clone();
        let id = format!("focus:{section_index}:{node}");
        let title = self
            .reader
            .toc_items()
            .iter()
            .find(|item| self.snapshot.active_toc_id.as_deref() == Some(item.id.as_str()))
            .map_or_else(
                || self.display_metadata.title.clone(),
                |item| item.label.clone(),
            );
        let reference = paragraph_reference(
            section_index,
            self.focus_unit_index + 1,
            &title,
            &node,
            0,
            &unit.text,
            self.language.resolved() == crate::preferences::AppLanguage::English,
        );
        self.chat.references.push(ChatReference { id, ..reference });
        self.chat.move_cursor_to_end = true;
    }

    /// Attach the active text selection as the chat reference, opening and
    /// focusing the chat panel if needed.
    pub(super) fn quote_selection_to_chat(&mut self) -> bool {
        let Some(selection) = self.selection.clone() else {
            return false;
        };
        let selected_text = selection.text.trim();
        if selected_text.is_empty() {
            return false;
        }
        let english = self.language.resolved() == crate::preferences::AppLanguage::English;
        let Some(reference) = selection_reference(
            self.source.as_ref(),
            &selection.ranges,
            selected_text,
            english,
        ) else {
            return false;
        };
        self.sync_focus_chat_session();
        self.chat.references.retain(|existing| {
            !existing.id.starts_with("focus:") && !existing.id.starts_with("selection:")
        });
        self.chat.references.push(reference);
        if !self.is_focus_mode() {
            self.mark_chat_selection(&selection.ranges);
        }
        self.cancel_text_selection();
        if self.is_focus_mode() {
            self.open_focus_assistant();
        } else {
            self.ui.assistant_presentation = super::AssistantPresentation::Sidebar;
            self.open_assistant_panel(AssistantPanel::Chat);
        }
        self.chat.move_cursor_to_end = true;
        true
    }

    #[allow(
        clippy::too_many_lines,
        reason = "reader background work is dispatched from one event-loop integration point"
    )]
    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) -> Option<std::time::Instant> {
        self.save_settled_scroll(runtime);
        self.dispatch_progress(runtime);
        if let Some(request) = self.pdf_ocr.availability_task.take_pending() {
            let proxy = proxy.clone();
            let book_id = self.book_id.clone();
            let job = request.payload;
            let id = request.id;
            let worker = runtime.spawn(async move {
                let probe_book = book_id.clone();
                let result = tokio::task::spawn_blocking(move || {
                    crate::plugins::pdf_native::selected_result_available(&probe_book)
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
                let _ = proxy.send_event(UserEvent::ReaderPdfNative(
                    super::PdfNativeTaskMessage::Availability {
                        book_id,
                        job,
                        message: TaskResult { id, result },
                    },
                ));
            });
            self.pdf_ocr.availability_task.attach_worker(worker);
        }
        let tick_started = std::time::Instant::now();
        let font_deadline = self.tick_pdf_fonts(runtime, proxy);
        let deadline = self.tick_semantic_layout(runtime, proxy)
            .into_iter().chain(font_deadline).min();
        if tick_started.elapsed().as_millis() >= 100 {
            crate::diagnostics::log(
                "reader.background_tick_slow",
                &[
                    crate::diagnostics::Field::F32(
                        "elapsed_ms",
                        tick_started.elapsed().as_secs_f32() * 1000.0,
                    ),
                    crate::diagnostics::Field::Usize(
                        "section",
                        self.reader.location().section_index,
                    ),
                ],
            );
        }
        if let Some(request) = self.search.task.take_pending() {
            let proxy = proxy.clone();
            runtime.spawn(async move {
                let id = request.id;
                let payload = request.payload;
                let result = tokio::task::spawn_blocking(move || {
                    search_book(payload.source.as_ref(), &payload.query, 200)
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
                let _ = proxy.send_event(UserEvent::ReaderSearch(SearchTaskMessage { id, result }));
            });
        }
        let mut chat_requests = Vec::new();
        if let Some(request) = self.chat.task.take_pending() {
            chat_requests.push(request);
        }
        if let Some(request) = self
            .book_chat
            .as_mut()
            .and_then(|chat| chat.task.take_pending())
        {
            chat_requests.push(request);
        }
        for chat in self.focus_chat_sessions.values_mut() {
            if let Some(request) = chat.task.take_pending() {
                chat_requests.push(request);
            }
        }
        for request in chat_requests {
            let proxy = proxy.clone();
            crate::diagnostics::log(
                "chat.task.start",
                &[
                    crate::diagnostics::Field::U64("id", request.id),
                    crate::diagnostics::Field::Usize(
                        "history_turns",
                        request.payload.history.len(),
                    ),
                    crate::diagnostics::Field::Usize(
                        "question_chars",
                        request.payload.question.chars().count(),
                    ),
                ],
            );
            let stream_proxy = proxy.clone();
            runtime.spawn(async move {
                let id = request.id;
                let payload = request.payload;
                let session_id = payload.session_id;
                let result = chat_with_book(
                    payload.source,
                    payload.format,
                    payload.kind,
                    payload.book_id,
                    payload.selection,
                    payload.annotations,
                    payload.settings,
                    payload.history,
                    payload.question,
                    payload.current,
                    payload.response_language,
                    payload.cancel,
                    move |content| {
                        let _ = stream_proxy.send_event(UserEvent::ReaderChatStream(
                            ChatStreamMessage {
                                id,
                                session_id,
                                content,
                            },
                        ));
                    },
                )
                .await;
                let _ = proxy.send_event(UserEvent::ReaderChat(ChatTaskMessage {
                    id,
                    session_id,
                    result,
                }));
            });
        }
        if !self.auto_content_paused() && let Some(request) = self.translation.task.take_pending() {
            let book_id = self.book_id.clone();
            let scheduler = self.semantic_layout.scheduler.clone();
            let sources = self
                .semantic_layout
                .originals
                .get(&request.payload.section_index)
                .map(|section| {
                    request
                        .payload
                        .blocks
                        .iter()
                        .filter_map(|b| section.blocks.get(b.block_index))
                        .flat_map(crate::plugins::semantic_layout::block_ranges)
                        .collect()
                })
                .unwrap_or_default();
            let task = rebook_app_core::reading_ai::Task {
                key: rebook_app_core::reading_ai::translation_key(
                    &book_id,
                    request.payload.section_index,
                    &request.payload.settings,
                    &request.payload.blocks,
                ),
                kind: rebook_app_core::reading_ai::Kind::Translation,
                section: request.payload.section_index,
                sources,
                prefetch: false,
            };
            super::semantic_layout::translation_task_event(
                &request.payload,
                request.id,
                "translation.started",
                serde_json::json!({}),
            );
            let section_inputs = self
                .translation_cache_inputs(request.payload.section_index)
                .unwrap_or_else(|| request.payload.blocks.clone());
            let proxy = proxy.clone();
            let worker = runtime.spawn(rebook_app_core::reading_cache::scoped(self.semantic_source.ticket(), async move {
                let id = request.id;
                let payload = request.payload;
                let batch_proxy = proxy.clone();
                let logging_task = payload.clone();
                let started = Instant::now();
                let cache = rebook_app_core::translation_cache::TranslationCache::open_blocks(
                    &book_id,
                    payload.section_index,
                    &payload.settings,
                    &section_inputs,
                )
                .ok()
                .map(|c| std::sync::Arc::new(std::sync::Mutex::new(c)));
                let mut remaining = payload.blocks;
                if let Some(cache_arc) = cache.as_ref()
                    && let Ok(cache_guard) = cache_arc.lock()
                {
                    let wanted: std::collections::HashSet<(usize, Option<usize>)> = remaining
                        .iter()
                        .map(|b| (b.block_index, b.segment_index))
                        .collect();
                    let cached: Vec<_> = cache_guard
                        .load()
                        .into_iter()
                        .filter(|t| wanted.contains(&(t.block_index, t.segment_index)))
                        .collect();
                    if !cached.is_empty() {
                        let cached_keys: std::collections::HashSet<(usize, Option<usize>)> = cached
                            .iter()
                            .map(|t| (t.block_index, t.segment_index))
                            .collect();
                        remaining
                            .retain(|b| !cached_keys.contains(&(b.block_index, b.segment_index)));
                        let _ = batch_proxy.send_event(UserEvent::ReaderTranslation(
                            TranslationTaskMessage::Batch {
                                id,
                                translations: cached,
                            },
                        ));
                    }
                }
                let result = if remaining.is_empty() {
                    Ok(())
                } else {
                    let glossary = crate::plugins::glossary::Context::new(
                        &book_id,
                        &payload.settings.target_language,
                        Some(payload.section_index),
                    );
                    let cache_for_cb = cache.clone();
                    scheduler
                        .run(
                            task,
                            &Default::default(),
                            crate::plugins::translate_blocks_with_glossary(
                                payload.settings,
                                remaining,
                                Some(glossary),
                                move |translations| {
                                    if let Some(cache_arc) = cache_for_cb.as_ref()
                                        && let Ok(mut cache_guard) = cache_arc.lock()
                                    {
                                        let _ = cache_guard.store(&translations);
                                    }
                                    let _ = batch_proxy.send_event(UserEvent::ReaderTranslation(
                                        TranslationTaskMessage::Batch { id, translations },
                                    ));
                                },
                            ),
                        )
                        .await
                };
                super::semantic_layout::translation_task_event(&logging_task, id, "translation.finished", serde_json::json!({"success":result.is_ok(),"elapsed_ms":started.elapsed().as_millis()}));
                let _ = proxy.send_event(UserEvent::ReaderTranslation(
                    TranslationTaskMessage::Complete(crate::async_task::TaskResult { id, result }),
                ));
            }));
            self.translation.task.attach_worker(worker);
        }
        if !self.auto_content_paused() && let Some(request) = self.translation.toc_task.take_pending() {
            let book_id = self.book_id.clone();
            let scheduler = self.semantic_layout.scheduler.clone();
            let task = rebook_app_core::reading_ai::Task {
                key: rebook_app_core::reading_ai::translation_key(
                    &book_id,
                    usize::MAX,
                    &request.payload.settings,
                    &request.payload.blocks,
                ),
                kind: rebook_app_core::reading_ai::Kind::Contents,
                section: usize::MAX,
                sources: vec![],
                prefetch: false,
            };
            let all_toc_inputs: Vec<TranslationBlockInput> = self
                .reader
                .toc_items()
                .into_iter()
                .enumerate()
                .map(|(block_index, row)| TranslationBlockInput {
                    block_index,
                    segment_index: None,
                    text: row.label.clone(),
                })
                .collect();
            let proxy = proxy.clone();
            let worker =
                runtime.spawn(rebook_app_core::reading_cache::scoped(self.semantic_source.ticket(), async move {
                    let id = request.id;
                    let payload = request.payload;
                    let cache_inputs = if all_toc_inputs.is_empty() {
                        &payload.blocks
                    } else {
                        &all_toc_inputs
                    };
                    let cache =
                        rebook_app_core::translation_cache::TranslationCache::open_text_inputs(
                            &format!("{book_id}-toc"),
                            &payload.settings,
                            cache_inputs,
                        )
                        .ok()
                        .map(|c| std::sync::Arc::new(std::sync::Mutex::new(c)));
                    let mut translations = Vec::new();
                    let mut remaining = payload.blocks;
                    if let Some(cache_arc) = cache.as_ref()
                        && let Ok(cache_guard) = cache_arc.lock()
                    {
                        let wanted: std::collections::HashSet<(usize, Option<usize>)> = remaining
                            .iter()
                            .map(|b| (b.block_index, b.segment_index))
                            .collect();
                        let cached: Vec<_> = cache_guard
                            .load()
                            .into_iter()
                            .filter(|t| wanted.contains(&(t.block_index, t.segment_index)))
                            .collect();
                        if !cached.is_empty() {
                            let cached_keys: std::collections::HashSet<(usize, Option<usize>)> =
                                cached
                                    .iter()
                                    .map(|t| (t.block_index, t.segment_index))
                                    .collect();
                            remaining.retain(|b| {
                                !cached_keys.contains(&(b.block_index, b.segment_index))
                            });
                            translations.extend(cached);
                        }
                    }
                    let result = if remaining.is_empty() {
                        Ok(translations)
                    } else {
                        let glossary = crate::plugins::glossary::Context::new(
                            &book_id,
                            &payload.settings.target_language,
                            None,
                        );
                        let cache_for_cb = cache.clone();
                        scheduler
                            .run(
                                task,
                                &Default::default(),
                                crate::plugins::translate_blocks_with_glossary(
                                    payload.settings,
                                    remaining,
                                    Some(glossary),
                                    |batch| {
                                        if let Some(cache_arc) = cache_for_cb.as_ref()
                                            && let Ok(mut cache_guard) = cache_arc.lock()
                                        {
                                            let _ = cache_guard.store(&batch);
                                        }
                                        translations.extend(batch);
                                    },
                                ),
                            )
                            .await
                            .map(|()| translations)
                    };
                    let _ = proxy.send_event(UserEvent::ReaderTocTranslation(
                        TocTranslationTaskMessage { id, result },
                    ));
                }));
            self.translation.toc_task.attach_worker(worker);
        }
        self.spawn_pending_pdf_toc(runtime, proxy);
        self.spawn_pending_pdf_ocr(runtime, proxy);
        if let Some(request) = self.pdf_ocr.native_task.take_pending() {
            let proxy = proxy.clone();
            let progress_proxy = proxy.clone();
            let book_id = request.payload.book_id.clone();
            let job = request.payload.job.clone();
            let progress_id = book_id.clone();
            let worker = runtime.spawn(async move {
                let id = request.id;
                let result = tokio::task::spawn_blocking(move || {
                    use crate::plugins::pdf_native::{self, TextSource};
                    let task = request.payload;
                    if task.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                        return Err("PDF reflow cancelled".into());
                    }
                    let automatic = matches!(task.action,
                        super::PdfNativeAction::Auto | super::PdfNativeAction::AutoRegenerate);
                    let regenerate = matches!(task.action,
                        super::PdfNativeAction::Regenerate | super::PdfNativeAction::AutoRegenerate);
                    let use_ocr = if automatic {
                        let assessment = rebook_formats::pdf_reflow::assess(
                            &task.path, &task.book_id, &task.cancelled,
                        )?;
                        tracing::info!(?assessment, book_id = %task.book_id, "PDF text route selected");
                        assessment.route == rebook_formats::pdf_reflow::TextRoute::Ocr
                    } else {
                        matches!(task.action, super::PdfNativeAction::Ocr)
                    };
                    if task.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                        return Err("PDF reflow cancelled".into());
                    }
                    if use_ocr {
                        if automatic && (regenerate || !crate::plugins::pdf_ocr_result_available(&task.book_id)
                            .map_err(|e| e.to_string())?) {
                            return Ok(super::PdfTextResult::NeedsOcr);
                        }
                        if !crate::plugins::pdf_ocr_result_available(&task.book_id)
                            .map_err(|e| e.to_string())?
                        {
                            return Err("No cached OCR result. Run PDF OCR first.".into());
                        }
                        pdf_native::select(&task.book_id, TextSource::Ocr)
                            .map_err(|e| e.to_string())?;
                        crate::plugins::set_pdf_ocr_view_mode(
                            &task.book_id,
                            PdfOcrViewMode::Reflow,
                        )
                        .map_err(|e| e.to_string())?;
                        return Ok(super::PdfTextResult::Ready(None));
                    }
                    if !regenerate
                        && pdf_native::open(&task.book_id)
                            .map_err(|e| e.to_string())?
                            .is_some()
                    {
                        pdf_native::select(&task.book_id, TextSource::Native)
                            .map_err(|e| e.to_string())?;
                        pdf_native::set_mode(&task.book_id, PdfOcrViewMode::Reflow)
                            .map_err(|e| e.to_string())?;
                        return Ok(super::PdfTextResult::Ready(None));
                    }
                    let mut last = None;
                    pdf_native::generate(
                        &task.path,
                        &task.original,
                        task.origin,
                        &task.cancelled,
                        move |page, total, phase| {
                            let percent = page * 100 / total.max(1);
                            if last != Some((percent, phase)) {
                                last = Some((percent, phase));
                                let _ = progress_proxy.send_event(UserEvent::ReaderPdfNative(
                                    super::PdfNativeTaskMessage::Progress {
                                        book_id: progress_id.clone(),
                                        job: task.job.clone(),
                                        id,
                                        page,
                                        total,
                                        phase,
                                    },
                                ));
                            }
                        },
                    )
                    .map(|stats| super::PdfTextResult::Ready(Some(stats)))
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                let _ = proxy.send_event(UserEvent::ReaderPdfNative(
                    super::PdfNativeTaskMessage::Complete {
                        book_id,
                        job,
                        message: crate::async_task::TaskResult { id, result },
                    },
                ));
            });
            self.pdf_ocr.native_task.attach_worker(worker);
        }
        if !self.pdf_ocr.retired_sources.is_empty() || self.pdf_ocr.retired_rasters.is_some() {
            let retired = std::mem::take(&mut self.pdf_ocr.retired_sources);
            let rasters = self.pdf_ocr.retired_rasters.take();
            runtime.spawn_blocking(move || {
                drop(retired);
                if let Some((id, fixed)) = rasters {
                    rebook_layout::retire_publication_rasters(&id, fixed);
                }
            });
        }
        if let Some(request) = self.pdf_ocr.original_task.take_pending() {
            let proxy = proxy.clone();
            let book_id = self.book_id.clone();
            let worker = runtime.spawn(async move {
                let id = request.id;
                let controller = Arc::clone(&request.payload.controller);
                let result = tokio::task::spawn_blocking(move || {
                    let source = request
                        .payload
                        .controller
                        .prepare_mode(request.payload.mode)?;
                    let index = request
                        .payload
                        .target
                        .as_ref()
                        .and_then(|target| {
                            source
                                .book()
                                .sections
                                .iter()
                                .position(|section| section.href.path() == target.path())
                        })
                        .unwrap_or(0);
                    source.parse_section(index).map_err(|error| error.to_string())?;
                    Ok::<_, String>((request.payload.mode == PdfOcrViewMode::Reflow).then(|| {
                        super::pdf_fonts::prepare(&request.payload.typography,
                            source.book().metadata.writing_system(), true)
                    }))
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
                let _ = proxy.send_event(UserEvent::ReaderPdfOriginal(PdfOriginalTaskMessage {
                    book_id,
                    controller,
                    message: crate::async_task::TaskResult { id, result },
                }));
            });
            self.pdf_ocr.original_task.attach_worker(worker);
        }
        deadline
    }

    fn spawn_pending_pdf_ocr(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if let Some(request) = self.pdf_ocr.task.take_pending() {
            let proxy = proxy.clone();
            let progress_proxy = proxy.clone();
            runtime.spawn(async move {
                let id = request.id;
                let payload = request.payload;
                let book_id = payload.book_id.clone();
                let progress_book_id = book_id.clone();
                let result = recognize_pdf(
                    payload.path,
                    payload.book_id,
                    payload.page_count,
                    payload.settings,
                    move |message| {
                        let _ = progress_proxy.send_event(UserEvent::ReaderPdfOcr(
                            PdfOcrTaskMessage::Progress {
                                book_id: progress_book_id.clone(),
                                id,
                                message,
                            },
                        ));
                    },
                )
                .await;
                let _ = proxy.send_event(UserEvent::ReaderPdfOcr(PdfOcrTaskMessage::Complete {
                    book_id,
                    message: crate::async_task::TaskResult { id, result },
                }));
            });
        }
    }

    fn spawn_pending_pdf_toc(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if let Some(request) = self.pdf_toc.task.take_pending() {
            let proxy = proxy.clone();
            let progress_proxy = proxy.clone();
            runtime.spawn(async move {
                let id = request.id;
                let payload = request.payload;
                let prepared = if let Some(controller) = payload.controller.clone() {
                    tokio::task::spawn_blocking(move || controller.original_lease())
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result)
                } else {
                    Ok(payload.source.clone())
                };
                let original = match prepared {
                    Ok(source) => source,
                    Err(error) => {
                        let _ = proxy.send_event(UserEvent::ReaderPdfToc(
                            PdfTocTaskMessage::Complete(Box::new(crate::async_task::TaskResult {
                                id,
                                result: Err(error),
                            })),
                        ));
                        return;
                    }
                };
                let book_id = payload.book_id.clone();
                let save_roles = payload.need_page_roles;
                let result = extract_pdf_metadata(
                    original.clone(),
                    payload.settings,
                    payload.need_toc,
                    payload.need_page_roles,
                    payload.missing.any(),
                    move |message| {
                        let _ = progress_proxy.send_event(UserEvent::ReaderPdfToc(
                            PdfTocTaskMessage::Progress { id, message },
                        ));
                    },
                )
                .await;
                let result = match result {
                    Ok(mut extraction) if save_roles => {
                        let roles = extraction.page_roles.clone();
                        let saved = tokio::task::spawn_blocking(move || {
                            crate::plugins::save_pdf_ocr_page_roles(
                                &book_id,
                                &roles,
                                original.as_ref(),
                            )
                        })
                        .await;
                        match saved {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => extraction
                                .warnings
                                .push(format!("Failed to save PDF page images: {error}")),
                            Err(error) => extraction
                                .warnings
                                .push(format!("Failed to save PDF page images: {error}")),
                        }
                        Ok(extraction)
                    }
                    result => result,
                };
                let _ = proxy.send_event(UserEvent::ReaderPdfToc(PdfTocTaskMessage::Complete(
                    Box::new(crate::async_task::TaskResult { id, result }),
                )));
            });
        }
    }

    pub(super) fn start_pdf_toc_generation(&mut self) {
        if self.pdf_toc.task.is_pending()
            || self.format != rebook_formats::BookFormat::Pdf
            || !self.plugin_settings.ocr_enabled
        {
            return;
        }
        self.pdf_toc.draft = None;
        self.pdf_toc.editing = false;
        self.pdf_toc.progress = "正在准备页面…".into();
        self.pdf_toc.task.begin(PdfTocTask {
            controller: self.pdf_ocr_controller.clone(),
            source: self.pdf_ocr_controller.as_ref().map_or_else(
                || Arc::clone(&self.source),
                |controller| controller.original_source(),
            ),
            book_id: self.book_id.clone(),
            need_toc: true,
            need_page_roles: true,
            missing: self.pdf_metadata_missing,
            settings: self.plugin_settings.clone(),
        });
    }

    pub(super) fn start_pdf_metadata_extraction(&mut self) {
        let need_toc = super::needs_generated_toc(self.source.as_ref());
        if self.pdf_toc.task.is_pending()
            || self.format != rebook_formats::BookFormat::Pdf
            || !self.plugin_settings.ocr_enabled
            || self.plugin_settings.ocr_endpoint().is_err()
            || (!need_toc && !self.pdf_metadata_missing.any())
        {
            return;
        }
        self.pdf_toc.progress = self
            .language
            .text("正在准备元数据提取…", "Preparing metadata extraction…")
            .into();
        self.pdf_toc.task.begin(PdfTocTask {
            controller: self.pdf_ocr_controller.clone(),
            source: self.pdf_ocr_controller.as_ref().map_or_else(
                || Arc::clone(&self.source),
                |controller| controller.original_source(),
            ),
            book_id: self.book_id.clone(),
            need_toc,
            need_page_roles: true,
            missing: self.pdf_metadata_missing,
            settings: self.plugin_settings.clone(),
        });
    }

    pub(super) fn start_pdf_ocr(&mut self) {
        if self.pdf_ocr.task.is_pending()
            || self.format != rebook_formats::BookFormat::Pdf
            || !self.plugin_settings.pdf_ocr_enabled
        {
            return;
        }
        if let Some(task) = self.pdf_ocr.native_task.active() {
            task.cancelled
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.pdf_ocr.native_task.cancel();
        self.pdf_ocr.native_progress.clear();
        self.pdf_ocr.progress = self.language.text("正在准备 PDF…", "Preparing PDF…").into();
        self.pdf_ocr.task.begin(PdfOcrTask {
            path: self.source_path.clone(),
            book_id: self.book_id.clone(),
            page_count: self.pdf_ocr_controller.as_ref().map_or_else(
                || self.source.book().sections.len(),
                |controller| controller.original_source().book().sections.len(),
            ),
            settings: self.plugin_settings.clone(),
            select_on_complete: true,
        });
        if !self.pdf_toc.task.is_pending()
            && self.plugin_settings.ocr_enabled
            && self.plugin_settings.ocr_endpoint().is_ok()
        {
            let need_toc = super::needs_generated_toc(self.source.as_ref());
            self.pdf_toc.progress = self
                .language
                .text("正在准备 PDF 信息识别…", "Preparing PDF recognition…")
                .into();
            self.pdf_toc.task.begin(PdfTocTask {
                controller: self.pdf_ocr_controller.clone(),
                source: self.pdf_ocr_controller.as_ref().map_or_else(
                    || Arc::clone(&self.source),
                    |controller| controller.original_source(),
                ),
                book_id: self.book_id.clone(),
                need_toc,
                need_page_roles: true,
                missing: self.pdf_metadata_missing,
                settings: self.plugin_settings.clone(),
            });
        }
    }

    pub(crate) fn complete_pdf_ocr(&mut self, message: PdfOcrTaskMessage) {
        match message {
            PdfOcrTaskMessage::Progress {
                book_id,
                id,
                message,
            } => {
                if book_id == self.book_id && self.pdf_ocr.task.in_flight(id).is_some() {
                    self.pdf_ocr.progress = message;
                }
            }
            PdfOcrTaskMessage::Complete { book_id, message } => {
                if book_id != self.book_id {
                    return;
                }
                let Some(request) = self.pdf_ocr.task.complete(message.id) else {
                    return;
                };
                self.pdf_ocr.progress.clear();
                match message.result {
                    Ok(()) => {
                        if !request.select_on_complete
                            && self
                                .source
                                .book()
                                .sections
                                .first()
                                .is_some_and(|s| s.id.as_str().starts_with("pdf-native-v"))
                        {
                            return;
                        }
                        // Explicit OCR completion selects its own derived source.
                        let _ = crate::plugins::pdf_native::select(
                            &self.book_id,
                            crate::plugins::pdf_native::TextSource::Ocr,
                        );
                        self.pdf_ocr.available = true;
                        self.pdf_ocr.mode = PdfOcrViewMode::Reflow;
                        self.persist_progress();
                        self.reopen_notice = Some(
                            self.language
                                .text(
                                    "OCR 识别完成，已切换到文字版式",
                                    "OCR completed; switched to text reflow",
                                )
                                .into(),
                        );
                        self.reopen_requested = Some(self.source_path.clone());
                    }
                    Err(error) => {
                        let prefix = self.language.text("PDF OCR 解析失败", "PDF OCR failed");
                        self.error_timer.show(
                            &mut self.error,
                            format!("{prefix}：{error}"),
                            Instant::now(),
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn refresh_synced_pdf_ocr(&mut self) {
        if self.format != rebook_formats::BookFormat::Pdf
            || self.pdf_ocr.available
            || self.pdf_ocr.task.is_pending()
            || self.pdf_ocr.native_task.is_pending()
            || self.pdf_ocr.original_task.is_pending()
            || self.pdf_ocr.availability_task.is_pending()
        {
            return;
        }
        self.pdf_ocr
            .availability_task
            .begin(uuid::Uuid::new_v4().to_string());
    }

    pub(super) fn toggle_pdf_ocr_view(&mut self) -> bool {
        if self.pdf_ocr.original_task.is_pending() {
            return false;
        }
        if !self.pdf_ocr.available {
            return false;
        }
        let Some(controller) = self.pdf_ocr_controller.clone() else {
            return false;
        };
        let mode = match self.pdf_ocr.mode {
            PdfOcrViewMode::Original => PdfOcrViewMode::Reflow,
            PdfOcrViewMode::Reflow => PdfOcrViewMode::Original,
        };
        let navigation_target = match self.pdf_ocr.mode {
            PdfOcrViewMode::Original => {
                controller.reflow_target_for_page(self.reader.location().section_index)
            }
            PdfOcrViewMode::Reflow => self
                .reader
                .current_preceding_anchor(PDF_PAGE_ANCHOR_PREFIX)
                .and_then(|fragment| controller.original_target_for_reflow_anchor(&fragment)),
        };
        self.pdf_ocr.original_task.begin(PdfOriginalTask {
            typography: self.pdf_fonts.typography.clone(),
            controller,
            target: navigation_target,
            mode,
        });
        true
    }

    pub(crate) fn complete_pdf_original(&mut self, message: PdfOriginalTaskMessage) {
        if message.book_id != self.book_id
            || self
                .pdf_ocr_controller
                .as_ref()
                .is_none_or(|controller| !Arc::ptr_eq(controller, &message.controller))
        {
            return;
        }
        let Some(request) = self.pdf_ocr.original_task.complete(message.message.id) else {
            return;
        };
        if self
            .pdf_ocr_controller
            .as_ref()
            .is_none_or(|controller| !Arc::ptr_eq(controller, &request.controller))
            || self.pdf_ocr.mode == request.mode
        {
            return;
        }
        match message.message.result {
            Ok(prepared) => {
                if request.mode == PdfOcrViewMode::Reflow
                    && request.typography != self.pdf_fonts.typography
                {
                    self.toggle_pdf_ocr_view();
                    return;
                }
                if !self.apply_pdf_ocr_view(request.mode, request.target, prepared) {
                    self.pdf_ocr
                        .retired_sources
                        .extend(request.controller.retire_inactive());
                }
            }
            Err(error) => {
                self.pdf_ocr
                    .retired_sources
                    .extend(request.controller.retire_inactive());
                self.show_error(format!(
                    "{}: {error}",
                    self.language
                        .text("加载阅读模式失败", "Failed to load reading view")
                ));
            }
        }
    }

    fn apply_pdf_ocr_view(
        &mut self,
        mode: PdfOcrViewMode,
        navigation_target: Option<rebook_publication::PublicationUrl>,
        fonts: Option<Box<rebook_reader::PreparedReaderFonts>>,
    ) -> bool {
        let Some(controller) = self.pdf_ocr_controller.clone() else {
            return false;
        };
        let previous_mode = self.pdf_ocr.mode;
        match set_pdf_ocr_view_mode(&self.book_id, mode) {
            Ok(()) => {
                self.persist_progress();
                controller.set_mode(mode);
                self.rewrite_source.clear_parsed_cache();
                let fixed_page = mode == PdfOcrViewMode::Original;
                self.translation_source
                    .set_fixed_page_replacement_only(fixed_page);
                let _ = self
                    .translation_source
                    .set_mode(self.plugin_settings.translation_mode);
                let previous_style = self.reader.style();
                let mut style = previous_style.clone();
                style.column_gap = if fixed_page {
                    0.0
                } else {
                    rebook_layout::ReaderStyle::default().column_gap
                };
                let configured = self.configured_layout;
                let layout = super::ReadingLayout::resolve(fixed_page, configured.mode, configured.spread);
                layout.apply(&mut style, &self.configured_typesetting);
                style.focus_footnote_icons = !fixed_page;
                if fixed_page {style.typesetting.mode=rebook_layout::TypesettingMode::Book;}
                self.discard_prepared_layout();
                let _=self.translation_source.clear();
                self.semantic_source.configure_desktop(
                    &crate::plugins::pdf_native::cache_identity(&self.book_id,self.rewrite_source.as_ref()),&self.plugin_settings,
                    !fixed_page
                        && style.typesetting.mode == rebook_layout::TypesettingMode::Unified,
                );
                if fonts.is_some() {
                    style.typography.clone_from(&self.pdf_fonts.typography);
                }
                match self.reader.refresh_source_with_fonts_at_href(
                    style, navigation_target.as_ref(), fonts,
                ) {
                    Ok(snapshot) => {
                        self.pdf_ocr.mode = mode;
                        if !fixed_page {
                            self.sync_pdf_font_snapshot(true);
                        }
                        self.pdf_fonts.task.cancel();
                        self.pdf_fonts.release_at = None;
                        if self.translation.enabled && !self.translation.render_enabled {
                            self.set_translation_rendering(true);
                            self.refresh_semantic_layout();
                        }
                        self.invalidate_semantic_plan("pdf_ocr_mode_changed");
                        self.reset_layout_anchors();
                        self.finish_mode_change(layout.mode);
                        self.apply_snapshot(snapshot, SnapshotEffects::static_content_change());
                        self.pdf_ocr
                            .retired_sources
                            .extend(controller.retire_inactive());
                        self.pdf_ocr.retired_rasters = Some((
                            self.book_id.clone(),
                            previous_mode == PdfOcrViewMode::Original,
                        ));
                        true
                    }
                    Err(error) => {
                        controller.set_mode(previous_mode);
                        self.semantic_source.configure_desktop(
                            &crate::plugins::pdf_native::cache_identity(&self.book_id,self.rewrite_source.as_ref()),&self.plugin_settings,
                            previous_style.focus_footnote_icons
                                && previous_style.typesetting.mode == rebook_layout::TypesettingMode::Unified,
                        );
                        self.rewrite_source.clear_parsed_cache();
                        let previous_fixed_page = previous_mode == PdfOcrViewMode::Original;
                        self.translation_source
                            .set_fixed_page_replacement_only(previous_fixed_page);
                        let _ = self
                            .translation_source
                            .set_mode(self.plugin_settings.translation_mode);
                        let _ = set_pdf_ocr_view_mode(&self.book_id, previous_mode);
                        self.error_timer.show(
                            &mut self.error,
                            format!(
                                "{}: {error}",
                                self.language
                                    .text("切换 PDF 版式失败", "Failed to switch PDF layout")
                            ),
                            Instant::now(),
                        );
                        false
                    }
                }
            }
            Err(error) => {
                self.error_timer.show(
                    &mut self.error,
                    format!(
                        "{}: {error}",
                        self.language
                            .text("切换 PDF 版式失败", "Failed to switch PDF layout")
                    ),
                    Instant::now(),
                );
                false
            }
        }
    }

    pub(crate) fn complete_pdf_toc(
        &mut self,
        message: PdfTocTaskMessage,
    ) -> Option<PdfMetadataUpdate> {
        match message {
            PdfTocTaskMessage::Progress { id, message } => {
                if self.pdf_toc.task.in_flight(id).is_some() {
                    self.pdf_toc.progress = message;
                }
                None
            }
            PdfTocTaskMessage::Complete(message) => {
                let request = self.pdf_toc.task.complete(message.id)?;
                self.pdf_toc.progress.clear();
                let update = match message.result {
                    Ok(extraction) => self.apply_pdf_metadata_extraction(&request, extraction),
                    Err(error) => {
                        let prefix = if request.need_toc && !request.missing.any() {
                            self.language
                                .text("PDF 目录识别失败", "PDF contents recognition failed")
                        } else {
                            self.language
                                .text("PDF 元数据提取失败", "PDF metadata extraction failed")
                        };
                        self.show_error(format!("{prefix}：{error}"));
                        None
                    }
                };
                if self.pdf_metadata_work_was_omitted(&request) {
                    self.start_pdf_metadata_extraction();
                }
                update
            }
        }
    }

    fn pdf_metadata_work_was_omitted(&self, request: &super::PdfTocTask) -> bool {
        (!request.need_toc && super::needs_generated_toc(self.source.as_ref()))
            || (self.pdf_metadata_missing.title && !request.missing.title)
            || (self.pdf_metadata_missing.authors && !request.missing.authors)
    }

    fn apply_pdf_metadata_extraction(
        &mut self,
        request: &super::PdfTocTask,
        mut extraction: crate::plugins::PdfMetadataExtraction,
    ) -> Option<PdfMetadataUpdate> {
        let mut failures = std::mem::take(&mut extraction.warnings);
        let mut update = None;
        let mut page_roles_updated = false;
        // Page images and their document references were persisted by the worker.
        if request.need_page_roles {
            page_roles_updated = true;
        }
        if request.missing.any() {
            match extraction.metadata.take() {
                Some(metadata) => match self.apply_recognized_pdf_metadata(
                    &request.book_id,
                    request.missing,
                    &metadata,
                ) {
                    Ok(metadata_update) => update = metadata_update,
                    Err(error) => failures.push(error),
                },
                None => failures.push(
                    self.language
                        .text(
                            "没有识别出 PDF 缺失的标题或作者",
                            "The missing PDF title or authors could not be recognized",
                        )
                        .to_owned(),
                ),
            }
            if failures.is_empty()
                && ((request.missing.title && self.pdf_metadata_missing.title)
                    || (request.missing.authors && self.pdf_metadata_missing.authors))
            {
                failures.push(
                    self.language
                        .text(
                            "没有完整识别出 PDF 缺失的标题或作者",
                            "The missing PDF title or authors were not fully recognized",
                        )
                        .to_owned(),
                );
            }
        }

        let mut reopens_reader = page_roles_updated && self.pdf_ocr.available;
        if let Some(draft) = extraction.toc {
            self.pdf_toc.draft = Some(draft);
            self.pdf_toc.editing = false;
            match self.apply_generated_toc() {
                Ok(()) => reopens_reader = true,
                Err(error) => failures.push(error),
            }
        } else if request.need_toc {
            failures.push(
                extraction
                    .toc_error
                    .unwrap_or_else(|| "没有识别出可用的 PDF 目录".into()),
            );
        }

        if reopens_reader && self.reopen_requested.is_none() {
            self.persist_progress();
            self.reopen_requested = Some(self.source_path.clone());
        }

        self.finish_pdf_metadata_extraction(request, &failures, reopens_reader);
        update
    }

    fn finish_pdf_metadata_extraction(
        &mut self,
        request: &super::PdfTocTask,
        failures: &[String],
        reopens_reader: bool,
    ) {
        let requested_metadata = request.missing.any();
        if failures.is_empty() {
            let success = if request.need_toc && !requested_metadata {
                self.language
                    .text("PDF 目录识别完成", "PDF contents recognized")
            } else if request.need_page_roles && !requested_metadata {
                self.language
                    .text("PDF 特殊页面识别完成", "Special PDF pages identified")
            } else {
                self.language
                    .text("PDF 元数据提取完成", "PDF metadata extracted")
            }
            .to_owned();
            if reopens_reader {
                self.reopen_notice = Some(success);
                self.reopen_error = None;
            } else {
                self.show_notice(success);
            }
            return;
        }

        let prefix = if request.need_toc && !requested_metadata {
            self.language
                .text("PDF 目录识别失败", "PDF contents recognition failed")
        } else {
            self.language
                .text("PDF 元数据提取失败", "PDF metadata extraction failed")
        };
        let error = format!("{prefix}：{}", failures.join("；"));
        if reopens_reader {
            self.reopen_error = Some(error);
            self.reopen_notice = None;
        } else {
            self.show_error(error);
        }
    }

    fn apply_recognized_pdf_metadata(
        &mut self,
        book_id: &str,
        missing: super::PdfMetadataMissing,
        metadata: &crate::generated_metadata::GeneratedPdfMetadata,
    ) -> Result<Option<PdfMetadataUpdate>, String> {
        let title_recognized = missing.title && !metadata.title.is_empty();
        let authors_recognized = missing.authors && !metadata.authors.is_empty();
        if !title_recognized && !authors_recognized {
            return Ok(None);
        }
        let mut cached = crate::generated_metadata::load(book_id)
            .unwrap_or_default()
            .unwrap_or_default();
        if !metadata.title.is_empty() {
            cached.title.clone_from(&metadata.title);
        }
        if !metadata.authors.is_empty() {
            cached.authors.clone_from(&metadata.authors);
        }
        cached.provider_name.clone_from(&metadata.provider_name);
        cached.model.clone_from(&metadata.model);
        crate::generated_metadata::save(book_id, &cached).map_err(|error| {
            format!(
                "{}：{error}",
                self.language
                    .text("保存 PDF 元数据缓存失败", "Failed to cache PDF metadata")
            )
        })?;
        if title_recognized {
            self.display_metadata.title.clone_from(&metadata.title);
            self.pdf_metadata_missing.title = false;
        }
        if authors_recognized {
            self.display_metadata.authors.clone_from(&metadata.authors);
            self.pdf_metadata_missing.authors = false;
        }
        Ok(Some(PdfMetadataUpdate {
            book_id: book_id.to_owned(),
            title: self.display_metadata.title.clone(),
            authors: self.display_metadata.authors.clone(),
        }))
    }

    pub(super) fn open_search(&mut self) {
        self.ui.sidebar_tab = SidebarTab::Search;
        self.search.focus_input = true;
        self.set_sidebar_open(true);
    }

    pub(super) fn start_search(&mut self) {
        if self.search.task.is_pending() {
            return;
        }
        let query = self.search.query.trim().to_owned();
        if query.is_empty() {
            self.search.status = self
                .language
                .text("请输入搜索内容", "Enter a search query")
                .into();
            return;
        }
        self.search.status = self.language.text("正在搜索…", "Searching…").into();
        self.search.results.clear();
        self.search.cards.clear();
        self.focused_mark = None;
        self.search.task.begin(SearchTask {
            source: Arc::clone(&self.source),
            query,
        });
        self.bump_scene_revision();
    }

    pub(crate) fn complete_search(&mut self, message: SearchTaskMessage) {
        let Some(_request) = self.search.task.complete(message.id) else {
            return;
        };
        match message.result {
            Ok(results) => {
                self.search.cards.clear();
                self.search.status = if results.is_empty() {
                    self.language
                        .text("没有找到匹配内容", "No matches found")
                        .into()
                } else {
                    match self.language.resolved() {
                        crate::preferences::AppLanguage::SimplifiedChinese => {
                            format!("找到 {} 处结果", results.len())
                        }
                        crate::preferences::AppLanguage::English => {
                            format!("Found {} matches", results.len())
                        }
                        other => format!("{} · {}", other.text("匹配结果","Matches"),results.len()),
                    }
                };
                self.search.results = results;
            }
            Err(error) => {
                self.search.results.clear();
                self.search.cards.clear();
                self.search.status = error;
            }
        }
    }

    pub(crate) fn go_to_search_result(&mut self, result: &BookSearchResult) {
        // Reveal authored cells before locating a hit that is currently represented by a chart.
        if self
            .semantic_source
            .chart_control(&result.range)
            .is_some_and(|(_, active)| active)
            && self.semantic_source.toggle_chart(&result.range)
        {
            self.focus_toc_override = None;
            self.pending_toc_navigation = None;
            self.focused_mark = Some(FocusedMark::search(result.range.clone()));
            self.semantic_layout.presentation_anchor = Some(result.range.clone());
            self.refresh_semantic_layout();
            return;
        }
        let navigation = self.reader.go_to_source(&result.range.start);
        match navigation {
            Ok(navigation) => {
                let focus_anchor = Some(result.range.start.clone());
                self.focus_toc_override = None;
                self.pending_toc_navigation = None;
                self.focused_mark = Some(FocusedMark::search(result.range.clone()));
                self.apply_snapshot(navigation.snapshot, SnapshotEffects::navigation());
                if self.is_focus_mode() {
                    self.focus_anchor = focus_anchor;
                    self.invalidate_focus_units();
                    self.focus_target_offset = None;
                    self.ui.focus_scroll_motion = None;
                }
            }
            Err(error) => {
                self.search.status = format!(
                    "{}: {error}",
                    self.language
                        .text("搜索结果跳转失败", "Failed to open search result")
                );
            }
        }
    }

    pub(super) fn toggle_assistant_panel(&mut self, panel: AssistantPanel) {
        self.log_diagnostic_snapshot("assistant.toggle.before", None);
        self.cancel_text_selection();
        if self.ui.assistant_panel == Some(panel)
            && self.ui.assistant_motion.target > 0.5
            && self.assistant_is_docked()
        {
            self.close_assistant_panel();
        } else {
            self.ui.assistant_presentation = super::AssistantPresentation::Sidebar;
            self.open_assistant_panel(panel);
        }
        self.log_diagnostic_snapshot("assistant.toggle.after", None);
    }

    pub(super) fn assistant_is_docked(&self) -> bool {
        !self.is_focus_mode()
            || self.ui.assistant_presentation == super::AssistantPresentation::Sidebar
    }

    pub(super) fn focus_assistant_popup_visible(&self) -> bool {
        self.is_focus_mode() && !self.assistant_is_docked() && self.ui.assistant_panel.is_some()
    }

    pub(super) fn open_focus_assistant(&mut self) {
        self.ui.assistant_presentation = super::AssistantPresentation::Popup;
        self.open_assistant_panel(AssistantPanel::Chat);
    }

    fn focus_chat_key_at(&self, index: usize) -> Option<String> {
        let range = &self.focus_units.get(index)?.range;
        Some(format!(
            "{}\u{1f}{}\u{1f}{}",
            range.start.spine.as_str(),
            range.start.node,
            range.start.text_offset
        ))
    }

    fn current_focus_chat_key(&self) -> Option<String> {
        self.focus_chat_key_at(self.focus_unit_index)
    }

    pub(super) fn sync_focus_chat_session(&mut self) {
        if self.assistant_is_docked() {
            self.restore_book_chat_session();
            return;
        }
        let Some(next_key) = self.current_focus_chat_key() else {
            return;
        };
        if self.focus_chat_session_key.as_deref() == Some(next_key.as_str()) {
            return;
        }

        let previous = std::mem::take(&mut self.chat);
        if let Some(previous_key) = self.focus_chat_session_key.take() {
            self.focus_chat_sessions.insert(previous_key, previous);
        } else {
            self.book_chat = Some(previous);
        }
        self.chat = self
            .focus_chat_sessions
            .remove(&next_key)
            .unwrap_or_default();
        self.focus_chat_session_key = Some(next_key);
        self.chat.move_cursor_to_end = true;
        self.chat_markdown = super::chat_markdown::ChatMarkdownState::default();

        if self.focus_assistant_popup_visible() {
            self.ui.assistant_panel = None;
            self.ui.assistant_keyboard_focus = false;
            self.ui.assistant_motion = super::Motion::settled(0.0);
        }
    }

    /// Whether the assistant panel is open. Closing keeps the panel in place until the
    /// motion settles, so the target has to be checked as well.
    pub(super) fn assistant_panel_is_open(&self) -> bool {
        self.ui.assistant_panel.is_some() && self.ui.assistant_motion.target > 0.5
    }

    /// Whether a pasted clipboard image goes to the composer.
    ///
    /// A focused composer owns the keyboard. Clipboard managers paste without
    /// the user touching the composer first — they restore the window and send
    /// the shortcut — so an image-only clipboard is also accepted while nothing
    /// else holds the keyboard. Otherwise the paste is dropped without a trace,
    /// which is indistinguishable from the shortcut not working.
    pub(crate) fn chat_composer_accepts_paste(&self, ctx: &egui::Context) -> bool {
        if !self.assistant_panel_is_open() {
            return false;
        }
        let Some(id) = self.chat.composer_id else {
            return false;
        };
        ctx.memory(|memory| memory.has_focus(id) || memory.focused().is_none())
    }

    /// Read the clipboard on the event-loop thread, then prepare the paste off it.
    ///
    /// The read stays on this thread because egui-winit reads the same clipboard
    /// for the paste event right after this handler, and two threads reading the
    /// Windows clipboard at once corrupt its heap.
    pub(crate) fn paste_chat_images(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if self.chat.paste_task.is_pending() {
            return;
        }
        let pasted = match crate::platform::chat_content() {
            crate::platform::ClipboardContent::Images(images) => ChatClipboard::Pixels(images),
            crate::platform::ClipboardContent::Files(paths) => ChatClipboard::Files(paths),
            crate::platform::ClipboardContent::Text | crate::platform::ClipboardContent::None => {
                return;
            }
        };
        let ordinal = self.chat.pending_images.len();
        self.chat.paste_task.begin(ordinal);
        let request = self.chat.paste_task.take_pending().unwrap();
        let session_id = self.chat.session_id;
        let proxy = proxy.clone();
        let worker = runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let images = match pasted {
                    ChatClipboard::Pixels(images) => images,
                    ChatClipboard::Files(paths) => crate::platform::read_image_files(&paths),
                };
                crate::plugins::chat_media::validate_image_count(ordinal + images.len())?;
                images
                    .into_iter()
                    .enumerate()
                    .map(|(index, image)| {
                        crate::plugins::chat_media::PendingChatImage::from_clipboard(
                            ordinal + index + 1,
                            image.width,
                            image.height,
                            image.rgba,
                        )
                    })
                    .collect()
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
            let _ = proxy.send_event(UserEvent::ReaderChatPaste(super::ChatPasteMessage {
                session_id,
                id: request.id,
                result,
            }));
        });
        self.chat.paste_task.attach_worker(worker);
    }

    pub(crate) fn complete_chat_paste(&mut self, message: super::ChatPasteMessage) {
        let Some(chat) = self.chat_state_mut_by_session(message.session_id) else {
            return;
        };
        if chat.paste_task.complete(message.id).is_none() {
            return;
        }
        match message.result {
            Ok(images) if !images.is_empty() => {
                if let Err(error) = crate::plugins::chat_media::validate_image_count(
                    chat.pending_images.len() + images.len(),
                ) {
                    chat.error = Some(error);
                    return;
                }
                chat.pending_images.extend(images);
                chat.move_cursor_to_end = true;
                chat.error = None;
            }
            Ok(_) => {}
            Err(error) => chat.error = Some(error),
        }
    }

    pub(super) fn remove_chat_pending_image(&mut self, index: usize) {
        if index < self.chat.pending_images.len() {
            self.chat.pending_images.remove(index);
        }
    }

    pub(super) fn restore_book_chat_session(&mut self) {
        let Some(previous_key) = self.focus_chat_session_key.take() else {
            return;
        };
        self.focus_chat_sessions
            .insert(previous_key, std::mem::take(&mut self.chat));
        self.chat = self.book_chat.take().unwrap_or_default();
        self.chat.move_cursor_to_end = true;
        self.chat_markdown = super::chat_markdown::ChatMarkdownState::default();
    }

    pub(super) fn current_chat_has_data(&self) -> bool {
        self.chat.has_data()
    }

    pub(super) fn focus_chat_has_data_at(&self, index: usize) -> bool {
        let Some(key) = self.focus_chat_key_at(index) else {
            return false;
        };
        if self.focus_chat_session_key.as_deref() == Some(key.as_str()) {
            return self.chat.has_data();
        }
        self.focus_chat_sessions
            .get(&key)
            .is_some_and(super::ChatUiState::has_data)
    }

    fn chat_state_mut_by_session(&mut self, session_id: u64) -> Option<&mut super::ChatUiState> {
        if self.chat.session_id == session_id {
            return Some(&mut self.chat);
        }
        if self
            .book_chat
            .as_ref()
            .is_some_and(|chat| chat.session_id == session_id)
        {
            return self.book_chat.as_mut();
        }
        self.focus_chat_sessions
            .values_mut()
            .find(|chat| chat.session_id == session_id)
    }

    pub(super) fn open_assistant_panel(&mut self, panel: AssistantPanel) {
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.sync_focus_chat_session();
        self.ui.assistant_panel = Some(panel);
        self.ui.assistant_keyboard_focus = true;
        self.chat.move_cursor_to_end = true;
        if self.ui.assistant_motion.animate_to(1.0) {
            self.ui.last_motion_tick = Some(std::time::Instant::now());
        }
    }

    pub(super) fn close_assistant_panel(&mut self) {
        self.log_diagnostic_snapshot("assistant.close.before", None);
        self.clear_chat_selection();
        self.ui.assistant_keyboard_focus = false;
        if self.ui.assistant_motion.animate_to(0.0) {
            self.ui.last_motion_tick = Some(std::time::Instant::now());
        }
        self.log_diagnostic_snapshot("assistant.close.after", None);
    }

    pub(super) fn send_chat(&mut self) {
        if self.chat.paste_task.is_pending() {
            return;
        }
        let raw = self.chat.input.trim().to_owned();
        if (raw.is_empty()
            && self.chat.references.is_empty()
            && self.chat.pending_images.is_empty())
            || self.chat.task.is_pending()
        {
            return;
        }
        match resolve_chat_command(&raw) {
            ChatCommandResolution::Disabled => {
                self.chat.error = Some(
                    self.language
                        .text("已停用正文改写技能。", "The rewrite command is disabled.")
                        .into(),
                );
            }
            ChatCommandResolution::MissingArguments {
                message,
                insert_text,
            } => {
                self.chat.messages.push(ChatTurn {
                    thinking_seconds: None,
                    progress: Vec::new(),
                    images: Vec::new(),
                    role: ChatRole::User,
                    content: raw.clone(),
                    display_content: Some(raw),
                });
                self.chat.messages.push(ChatTurn {
                    thinking_seconds: None,
                    progress: Vec::new(),
                    images: Vec::new(),
                    role: ChatRole::Assistant,
                    content: message,
                    display_content: None,
                });
                self.chat.input = insert_text.into();
                self.chat.cursor_char_index = self.chat.input.chars().count();
                self.chat.move_cursor_to_end = true;
                self.chat.suggestion_index = 0;
                self.chat.error = None;
            }
            ChatCommandResolution::Resolved {
                display,
                prompt,
                kind,
            } => {
                let references = self.chat.references.clone();
                let prompt = build_chat_prompt_with_references(
                    &prompt,
                    &references,
                    self.language.resolved() == crate::preferences::AppLanguage::English,
                );
                self.queue_chat_with_kind(prompt, Some(display), kind);
                if self.chat.task.is_pending() {
                    self.chat.input.clear();
                    self.chat.references.clear();
                    self.chat.cursor_char_index = 0;
                    self.chat.suggestion_index = 0;
                } else {
                    self.chat.input = raw.clone();
                }
            }
            ChatCommandResolution::NotCommand | ChatCommandResolution::Unknown => {
                let references = self.chat.references.clone();
                let display = if raw.is_empty() {
                    references
                        .iter()
                        .map(|reference| format!("@{}", reference.label))
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    raw.clone()
                };
                let prompt = build_chat_prompt_with_references(
                    &raw,
                    &references,
                    self.language.resolved() == crate::preferences::AppLanguage::English,
                );
                self.queue_chat(prompt, (!references.is_empty()).then_some(display));
                if self.chat.task.is_pending() {
                    self.chat.input.clear();
                    self.chat.references.clear();
                    self.chat.cursor_char_index = 0;
                    self.chat.suggestion_index = 0;
                } else {
                    self.chat.input = raw;
                }
            }
        }
    }

    pub(super) fn select_chat_command(&mut self, command: ChatCommand) {
        if !self.chat.task.is_pending() {
            self.chat.input = command.insert_text.into();
            self.chat.cursor_char_index = self.chat.input.chars().count();
            self.chat.suggestion_index = 0;
            self.chat.move_cursor_to_end = true;
            self.chat.error = None;
        }
    }

    pub(super) fn current_chat_reference_suggestions(&mut self) -> Vec<ChatReference> {
        let Some(token) = chat_reference_token(
            &self.chat.input,
            self.chat.cursor_char_index,
            &self.chat.references,
        ) else {
            return Vec::new();
        };
        self.refresh_chat_reference_options();
        chat_reference_suggestions(
            &self.chat.reference_options,
            &self.chat.references,
            &token.query,
        )
    }

    pub(super) fn select_chat_reference(&mut self, reference: ChatReference) {
        if self.chat.task.is_pending() {
            return;
        }
        let Some(token) = chat_reference_token(
            &self.chat.input,
            self.chat.cursor_char_index,
            &self.chat.references,
        ) else {
            return;
        };
        let (input, cursor_char_index) =
            insert_chat_reference(&self.chat.input, &token, &reference);
        if !self
            .chat
            .references
            .iter()
            .any(|item| item.id == reference.id)
        {
            self.chat.references.push(reference);
        }
        self.chat.input = input;
        self.chat.cursor_char_index = cursor_char_index;
        self.chat.suggestion_index = 0;
        self.chat.move_cursor_to_end = true;
        self.chat.error = None;
    }

    pub(super) fn remove_chat_reference(&mut self, id: &str) {
        self.chat.references.retain(|reference| reference.id != id);
    }

    fn refresh_chat_reference_options(&mut self) {
        let location = (
            self.snapshot.location.section_index,
            self.snapshot.location.segment_index,
            self.snapshot.location.page_index,
        );
        if self.chat.reference_options_location == Some(location) {
            return;
        }
        let section_index = location.0;
        let english = self.language.resolved() == crate::preferences::AppLanguage::English;
        let book_title = self.source.book().metadata.title.trim().to_owned();
        let mut options = vec![ChatReference {
            id: "book:full-text".into(),
            kind: ChatReferenceKind::Book,
            label: if english { "Full text" } else { "全文" }.into(),
            description: if book_title.is_empty() {
                if english { "Entire book" } else { "整本书" }.into()
            } else {
                book_title
            },
            link: "link://book".into(),
            excerpt: None,
        }];

        let mut section_titles = Vec::new();
        if let Ok(section) = self.source.parse_section(section_index) {
            let title = section_title(self.source.as_ref(), section_index, &section.blocks);
            section_titles.push((section_index, title.clone()));
            options.push(ChatReference {
                id: format!("section:{section_index}"),
                kind: ChatReferenceKind::Section,
                label: title.clone(),
                description: if english {
                    format!("Current chapter · {}", section_index + 1)
                } else {
                    format!("当前章节 · {}", section_index + 1)
                },
                link: chat_citation_link(section_index, None),
                excerpt: None,
            });
        }

        let Ok(fragments) = self.reader.current_visible_text_fragments() else {
            self.chat.reference_options = options;
            return;
        };
        let visible_paragraphs = visible_chat_paragraphs(fragments);
        for (paragraph_index, (section_index, node, part_index, text)) in
            visible_paragraphs.into_iter().enumerate()
        {
            let title_index = section_titles
                .iter()
                .position(|(candidate, _)| *candidate == section_index);
            let title_index = title_index.unwrap_or_else(|| {
                let title = self.source.parse_section(section_index).map_or_else(
                    |_| {
                        format!(
                            "{} {}",
                            if english { "Chapter" } else { "章节" },
                            section_index + 1
                        )
                    },
                    |section| section_title(self.source.as_ref(), section_index, &section.blocks),
                );
                section_titles.push((section_index, title));
                section_titles.len() - 1
            });
            options.push(paragraph_reference(
                section_index,
                paragraph_index + 1,
                &section_titles[title_index].1,
                &node,
                part_index,
                &text,
                english,
            ));
            if options.len() >= 120 {
                break;
            }
        }
        self.chat.reference_options = options;
        self.chat.reference_options_location = Some(location);
    }

    pub(super) fn explain_selection(&mut self) {
        let Some(selection) = self.selection.clone() else {
            return;
        };
        let selected_text = selection.text.trim();
        let english = self.language.resolved() == crate::preferences::AppLanguage::English;
        let question = match self.language.resolved() {
            crate::preferences::AppLanguage::SimplifiedChinese => format!(
                "请结合所引用的原文语境解释选中的内容。说明它的直接含义、在本段中的作用，以及理解它所需的背景；不要脱离原文进行无依据推测。\n\n选中文字：\n{selected_text}"
            ),
            crate::preferences::AppLanguage::English => format!(
                "Explain the selected text using the referenced source context. Cover its direct meaning, its role in the passage, and any background needed to understand it. Do not speculate beyond the source.\n\nSelected text:\n{selected_text}"
            ),
            other => format!(
                "Explain this selection in {} using the source context.\n\n{selected_text}",
                other.translation_target()
            ),
        };
        let references = selection_reference(
            self.source.as_ref(),
            &selection.ranges,
            selected_text,
            english,
        )
        .into_iter()
        .collect::<Vec<_>>();
        let prompt = build_chat_prompt_with_references(&question, &references, english);
        let display_content = Some(if english {
            format!("Explain: “{}”", clip_chat_reference_text(selected_text, 72))
        } else {
            format!("解释：“{}”", clip_chat_reference_text(selected_text, 72))
        });
        if self.is_focus_mode() {
            self.focused_mark = Some(FocusedMark::assistant(selection.ranges));
        } else {
            self.mark_chat_selection(&selection.ranges);
        }
        self.cancel_text_selection();
        if self.is_focus_mode() {
            self.open_focus_assistant();
        } else {
            self.open_assistant_panel(AssistantPanel::Chat);
        }
        self.queue_chat(prompt, display_content);
    }

    pub(super) fn open_chat_citation(&mut self, locator: &str) {
        let locators = locator
            .lines()
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        let citations = locators
            .iter()
            .filter_map(|locator| parse_chat_citation(locator))
            .collect::<Vec<_>>();
        let Some(citation) = citations.first() else {
            self.chat.error = Some(
                self.language
                    .text("引用链接无效", "Invalid citation link")
                    .into(),
            );
            return;
        };
        if citations.len() != locators.len()
            || citations
                .iter()
                .any(|candidate| candidate.section_index != citation.section_index)
        {
            self.chat.error = Some(
                self.language
                    .text("引用链接无效", "Invalid citation link")
                    .into(),
            );
            return;
        }
        let target_ranges = citations
            .iter()
            .filter_map(|citation| {
                citation.node.as_deref().and_then(|node| {
                    source_range_for_node(self.source.as_ref(), citation.section_index, node)
                })
            })
            .collect::<Vec<_>>();
        let target_range = target_ranges.first();
        let result = if let Some(range) = &target_range {
            self.reader.go_to_source(&range.start)
        } else {
            self.reader.go_to_section(citation.section_index)
        };
        match result {
            Ok(result) => {
                let focus_anchor = target_range.map(|range| range.start.clone());
                self.focused_mark =
                    (!target_ranges.is_empty()).then(|| FocusedMark::assistant(target_ranges));
                self.apply_snapshot(
                    result.snapshot,
                    SnapshotEffects {
                        marks: MarkRetention::ClearSelectedHighlight,
                        ..SnapshotEffects::navigation()
                    },
                );
                if self.is_focus_mode() {
                    self.focus_anchor = focus_anchor;
                    self.invalidate_focus_units();
                    self.focus_target_offset = None;
                    self.ui.focus_scroll_motion = None;
                }
            }
            Err(error) => {
                self.chat.error = Some(format!(
                    "{}: {error}",
                    self.language
                        .text("无法跳转到引用", "Unable to open citation")
                ));
            }
        }
    }

    pub(super) fn queue_chat(&mut self, question: String, display_content: Option<String>) {
        self.queue_chat_with_kind(question, display_content, ChatRequestKind::Normal);
    }

    fn queue_chat_with_kind(
        &mut self,
        question: String,
        display_content: Option<String>,
        kind: ChatRequestKind,
    ) {
        if self.chat.paste_task.is_pending() {
            return;
        }
        if let Err(error) = self.plugin_settings.chat_endpoint() {
            crate::diagnostics::log(
                "chat.queue.rejected",
                &[
                    crate::diagnostics::Field::Text("reason", "invalid_endpoint"),
                    crate::diagnostics::Field::Usize("error_chars", error.chars().count()),
                ],
            );
            self.chat.error = Some(error);
            self.open_assistant_panel(AssistantPanel::Chat);
            return;
        }
        let mut selection = self.selection.as_ref().map(|selection| ChatSelection {
            images: Vec::new(),
            text: selection.text.clone(),
            ranges: selection.ranges.clone(),
        });
        if self.is_focus_mode()
            && !self.assistant_is_docked()
            && (selection.is_none() || self.focus_selection_anchor.is_none())
            && let Some(unit) = self.focus_units.get(self.focus_unit_index)
        {
            selection = Some(ChatSelection {
                images: Vec::new(),
                text: unit.text.clone(),
                ranges: unit.paint_ranges.clone(),
            });
        }
        // Whether the images in this turn came from the book selection, which
        // is what the prompt note below describes.
        let mut book_images = false;
        if kind == ChatRequestKind::Normal
            && let Some(selection) = &mut selection
        {
            match crate::plugins::chat_media::capture_images(
                self.source.as_ref(),
                &selection.ranges,
            ) {
                Ok(mut images) => {
                    for image in &mut images {
                        if let Some(cached) = self
                            .chat
                            .messages
                            .iter()
                            .flat_map(|turn| &turn.images)
                            .find(|cached| *cached == image)
                        {
                            *image = cached.clone();
                        }
                    }
                    book_images = !images.is_empty();
                    selection.images = images;
                }
                Err(error) => {
                    self.chat.error = Some(error);
                    self.chat.input = display_content.clone().unwrap_or_else(|| question.clone());
                    return;
                }
            }
        }
        let book_image_count = selection.as_ref().map_or(0, |s| s.images.len());
        if let Err(error) = crate::plugins::chat_media::validate_image_count(
            book_image_count + self.chat.pending_images.len(),
        ) {
            self.chat.error = Some(error);
            self.chat.input = display_content.clone().unwrap_or_else(|| question.clone());
            return;
        }
        let pasted_images: Vec<_> = std::mem::take(&mut self.chat.pending_images)
            .into_iter()
            .map(crate::plugins::chat_media::PendingChatImage::into_image)
            .collect();
        if !pasted_images.is_empty() {
            // A pasted image needs a turn even when no book text is selected.
            let selection = selection.get_or_insert_with(|| ChatSelection {
                images: Vec::new(),
                text: String::new(),
                ranges: Vec::new(),
            });
            selection.images.extend(pasted_images);
        }
        let images = selection
            .as_ref()
            .map(|s| s.images.clone())
            .unwrap_or_default();
        let footnotes = if self.is_focus_mode()
            && !self.assistant_is_docked()
            && kind == ChatRequestKind::Normal
        {
            selection.as_ref().and_then(|selection| {
                match super::chat_footnotes::capture(
                    self.rewrite_source.as_ref(),
                    self.translation
                        .render_enabled
                        .then_some(self.source.as_ref()),
                    &selection.ranges,
                ) {
                    Ok(notes) => notes,
                    Err(_) => Some("关联脚注资料读取失败，请勿猜测缺失的脚注内容。".to_owned()),
                }
            })
        } else {
            None
        };
        let display_content = if images.is_empty() && footnotes.is_none() {
            display_content
        } else {
            display_content
                .or_else(|| Some(question.clone()))
                .filter(|content| !content.trim().is_empty())
                .or_else(|| Some(self.language.text("（图片）", "(image)").to_owned()))
        };
        let question = if book_images {
            format!(
                "{question}\n\n前 {book_image_count} 张图片来自本次选中的书籍内容，按原文顺序附上；其余图片由用户粘贴。请结合图片和以下文字回答：\n{}",
                selection
                    .as_ref()
                    .map(|s| s.text.chars().take(20_000).collect::<String>())
                    .unwrap_or_default()
            )
        } else {
            question
        };
        let question = if let Some(footnotes) = footnotes {
            format!("{question}\n\n{footnotes}")
        } else {
            question
        };
        let history = self.chat.messages.clone();
        self.chat.messages.push(ChatTurn {
            thinking_seconds: None,
            progress: Vec::new(),
            images,
            role: ChatRole::User,
            content: question.clone(),
            display_content,
        });
        self.chat.error = None;
        let history_turns = history.len();
        let question_chars = question.chars().count();
        let question_lines = question.lines().count();
        let current = self.chat_reading_context();
        let cancel = Arc::new(tokio::sync::Notify::new());
        let id = self.chat.task.begin(ChatTask {
            cancel: Arc::clone(&cancel),
            session_id: self.chat.session_id,
            source: Arc::clone(&self.source),
            format: self.format,
            kind,
            book_id: self.book_id.clone(),
            selection,
            annotations: self.highlights.clone(),
            settings: {
                let mut settings = self.plugin_settings.clone();
                if settings.web_search.enabled {
                    settings.web_search.enabled = self
                        .chat
                        .web_search_enabled
                        .unwrap_or(true);
                }
                settings
            },
            history,
            question,
            current,
            response_language: self.language.translation_target().into(),
        });
        self.chat.streaming = Some(ChatStreamingState {
            thinking_seconds: None,
            started: Instant::now(),
            progress: Vec::new(),
            reasoning_index: None,
            tools: HashMap::new(),
            task_id: id,
            content: String::new(),
        });
        crate::diagnostics::log(
            "chat.queue",
            &[
                crate::diagnostics::Field::U64("id", id),
                crate::diagnostics::Field::Usize("history_turns", history_turns),
                crate::diagnostics::Field::Usize("question_chars", question_chars),
                crate::diagnostics::Field::Usize("question_lines", question_lines),
            ],
        );
    }

    fn chat_reading_context(&self) -> ChatReadingContext {
        let location = self.snapshot.location;
        let active_toc = self
            .snapshot
            .active_toc_id
            .as_deref()
            .and_then(|id| self.reader.toc_items().iter().find(|item| item.id == id));
        let toc_label = active_toc.map(|item| item.label.clone());
        let toc_href = active_toc
            .and_then(|item| item.target.as_ref())
            .map(ToString::to_string);
        let book = self.source.book();
        let fixed_page = book.metadata.layout == RenditionLayout::PrePaginated;
        let spine = book.sections.get(location.section_index);
        let current_title = if fixed_page {
            toc_label
                .clone()
                .unwrap_or_else(|| format!("第 {} 页", location.section_index + 1))
        } else {
            section_title(self.source.as_ref(), location.section_index, &[])
        };
        let to_f64 = |value: usize| f64::from(u32::try_from(value).unwrap_or(u32::MAX));
        let page_fraction = if location.page_count <= 1 {
            0.0
        } else {
            to_f64(location.page_index) / to_f64(location.page_count - 1)
        };
        let section_fraction = ((to_f64(location.segment_index) + page_fraction)
            / to_f64(location.segment_count.max(1)))
        .clamp(0.0, 1.0);
        ChatReadingContext {
            unit_index: location.section_index,
            unit_id: spine.map(|item| item.id.as_str().to_owned()),
            unit_kind: if fixed_page { "page" } else { "section" }.into(),
            unit_title: Some(current_title.clone()),
            section_index: location.section_index,
            section_id: if fixed_page {
                None
            } else {
                spine.map(|item| item.id.as_str().to_owned())
            },
            section_title: if fixed_page {
                None
            } else {
                Some(current_title)
            },
            toc_label,
            toc_href,
            section_fraction,
            total_fraction: self.snapshot.total_progression,
            segment_index: location.segment_index,
            segment_count: location.segment_count,
            page_index: if fixed_page {
                location.section_index
            } else {
                location.page_index
            },
            page_count: if fixed_page {
                book.sections.len()
            } else {
                location.page_count
            },
        }
    }

    pub(crate) fn complete_chat(&mut self, message: ChatTaskMessage) {
        let Some(chat) = self.chat_state_mut_by_session(message.session_id) else {
            crate::diagnostics::log(
                "chat.complete.stale",
                &[crate::diagnostics::Field::U64("id", message.id)],
            );
            return;
        };
        if chat.task.complete(message.id).is_none() {
            crate::diagnostics::log(
                "chat.complete.stale",
                &[crate::diagnostics::Field::U64("id", message.id)],
            );
            return;
        }
        let stream = chat.streaming.take();
        let progress = stream
            .as_ref()
            .map(|s| s.progress.clone())
            .unwrap_or_default();
        let session_id = message.session_id;
        let thinking_seconds = stream.as_ref().map(|s| {
            s.thinking_seconds
                .unwrap_or_else(|| s.started.elapsed().as_secs())
        });
        match message.result {
            Ok(response) => {
                log_completed_chat(message.id, &response);
                if let Some(chat) = self.chat_state_mut_by_session(session_id) {
                    chat.messages.push(ChatTurn {
                        thinking_seconds,
                        progress,
                        images: Vec::new(),
                        role: ChatRole::Assistant,
                        content: response.content,
                        display_content: None,
                    });
                    if !response.annotation_actions.is_empty() {
                        chat.pending_annotation_actions = response.annotation_actions;
                    }
                    chat.error = None;
                }
            }
            Err(error) => {
                crate::diagnostics::log(
                    "chat.complete.error",
                    &[
                        crate::diagnostics::Field::U64("id", message.id),
                        crate::diagnostics::Field::Usize("error_chars", error.chars().count()),
                    ],
                );
                if let Some(chat) = self.chat_state_mut_by_session(session_id) {
                    if let Some(mut stream) = stream {
                        stream.progress.push(error.clone());
                        if !stream.progress.is_empty() || !stream.content.is_empty() {
                            chat.messages.push(ChatTurn {
                                thinking_seconds,
                                progress: stream.progress,
                                content: stream.content,
                                images: Vec::new(),
                                role: ChatRole::Assistant,
                                display_content: None,
                            });
                        }
                    }
                    chat.error = Some(error);
                }
            }
        }
    }

    pub(crate) fn update_chat_stream(&mut self, message: ChatStreamMessage) {
        let Some(chat) = self.chat_state_mut_by_session(message.session_id) else {
            return;
        };
        let Some(streaming) = chat.streaming.as_mut() else {
            return;
        };
        if streaming.task_id != message.id {
            return;
        }
        match message.content {
            crate::plugins::ChatStreamEvent::Content(content) => {
                if !content.is_empty() && streaming.thinking_seconds.is_none() {
                    streaming.thinking_seconds = Some(streaming.started.elapsed().as_secs());
                }
                streaming.content = content;
            }
            crate::plugins::ChatStreamEvent::Reasoning(text) => {
                let index = *streaming.reasoning_index.get_or_insert_with(|| {
                    streaming.progress.push(String::new());
                    streaming.progress.len() - 1
                });
                if streaming.progress[index].len() < 100_000 {
                    streaming.progress[index].push_str(&text);
                }
            }
            crate::plugins::ChatStreamEvent::Tool { id, text, done } => {
                streaming.reasoning_index = None;
                let index = *streaming.tools.entry(id).or_insert_with(|| {
                    streaming.progress.push(String::new());
                    streaming.progress.len() - 1
                });
                streaming.progress[index] =
                    format!("{} {}", text.trim_end(), if done { "✓" } else { "…" });
            }
        }
    }

    pub(super) fn start_new_chat(&mut self) {
        if !self.chat.task.is_pending() {
            let web_search_enabled = self.chat.web_search_enabled;
            self.chat = super::ChatUiState::default();
            self.chat.web_search_enabled = web_search_enabled;
            self.chat.move_cursor_to_end = true;
            self.chat_markdown = super::chat_markdown::ChatMarkdownState::default();
            self.ui.assistant_keyboard_focus = true;
        }
    }

    pub(super) fn confirm_chat_annotation_actions(&mut self) {
        let actions = std::mem::take(&mut self.chat.pending_annotation_actions);
        let mut error = None;
        for action in actions {
            let result = match action {
                ChatAnnotationAction::Create(annotation) => {
                    self.highlight_store.insert(&annotation).map(|()| true)
                }
                ChatAnnotationAction::Update(annotation) => {
                    self.highlight_store.update(&annotation)
                }
                ChatAnnotationAction::Delete { annotation_id } => {
                    self.highlight_store.remove(&annotation_id)
                }
            };
            if let Err(action_error) = result {
                error = Some(action_error.to_string());
                break;
            }
        }
        self.highlights = self.highlight_store.for_book(&self.book_id);
        self.selected_highlight_id = None;
        self.bump_scene_revision();
        self.chat.error = error.map(|error| {
            format!(
                "{}: {error}",
                self.language.text(
                    "应用 AI 批注操作失败",
                    "Failed to apply AI annotation actions"
                )
            )
        });
    }

    pub(super) fn cancel_chat_annotation_actions(&mut self) {
        self.chat.pending_annotation_actions.clear();
    }

    pub(super) fn toggle_translation(&mut self) {
        self.cancel_text_selection();
        self.translation.clear_error();
        if self.translation.enabled {
            self.translation.enabled = false;
            self.pdf_fonts.task.cancel();
            if let Some(paths) = rebook_app_core::environment::paths() {
                let _ = rebook_app_core::reading::save_book_translation_enabled(
                    paths.data_dir(),
                    &self.book_id,
                    false,
                );
            }
            self.cancel_translation_request("translation_disabled");
            self.translation.toc_task.cancel();
            let was_rendering = self.translation.render_enabled;
            if !self.set_translation_rendering(false) {
                return;
            }
            if was_rendering {
                self.refresh_translation_view();
            }
            return;
        }

        if let Err(error) = self.plugin_settings.translation_endpoint() {
            let error = self.language.translation_error(&error);
            self.translation.show_error(error.clone(), Instant::now());
            self.error = Some(error);
            return;
        }
        self.translation_source.set_fixed_page_replacement_only(
            self.fixed_canvas()
                || (self.format == rebook_formats::BookFormat::Pdf
                    && self.pdf_ocr.mode == PdfOcrViewMode::Original),
        );
        if let Err(error) = self
            .translation_source
            .set_mode(self.plugin_settings.translation_mode)
        {
            self.translation.show_error(error, Instant::now());
            return;
        }
        let target = self
            .plugin_settings
            .resolved_target_language(crate::preferences::AppLanguage::system_translation_target());
        if let Err(error) = self.translation_source.set_target_language(&target) {
            self.show_error(error);
            return;
        }
        self.translation.enabled = true;
        self.pdf_fonts.release_at = None;
        self.resume_content_after_navigation();
        if let Some(paths) = rebook_app_core::environment::paths() {
            let _ = rebook_app_core::reading::save_book_translation_enabled(
                paths.data_dir(),
                &self.book_id,
                true,
            );
        }
        // Translation requests and cached results may arrive while fonts load.
        // Only switch the display source once the replacement text can be shaped.
        if (!self.original_pdf() || self.pdf_fonts.loaded) && self.set_translation_rendering(true) {
            self.refresh_translation_view();
        }
        self.queue_visible_section_translation();
        self.queue_toc_translation();
    }

    pub(super) fn dismiss_translation_notice(&mut self) {
        self.translation.clear_error();
    }

    pub(super) fn queue_visible_section_translation(&mut self) {
        // The shared visible-content scheduler observes the latest viewport on
        // the next UI tick; it owns debounce, preemption and batch selection.
    }

    pub(crate) fn resume_after_focus(&mut self) {
        if self.translation.enabled
            && !self.translation.task.is_pending()
            && !self.semantic_layout.failed.is_empty()
        {
            self.semantic_layout.failed.clear();
            self.translation.clear_error();
        }
    }

    pub(super) fn queue_toc_translation(&mut self) {
        if self.auto_content_paused() || !self.translation.enabled || self.translation.toc_task.is_pending() {
            return;
        }
        let mut toc_ids = Vec::new();
        let mut blocks = Vec::new();
        for (block_index, row) in self.reader.toc_items().into_iter().enumerate() {
            toc_ids.push(row.id.clone());
            if row.label.trim().is_empty() || self.translation.toc_labels.contains_key(&row.id) {
                continue;
            }
            blocks.push(TranslationBlockInput {
                block_index,
                segment_index: None,
                text: row.label.clone(),
            });
        }
        if blocks.is_empty() {
            return;
        }
        let mut settings = self.plugin_settings.clone();
        settings.target_language = settings
            .resolved_target_language(crate::preferences::AppLanguage::system_translation_target());
        self.translation.toc_task.begin(TocTranslationTask {
            toc_ids,
            settings,
            blocks,
        });
    }

    pub(crate) fn complete_translation(&mut self, message: TranslationTaskMessage) {
        match message {
            TranslationTaskMessage::Batch { id, translations } => {
                let Some(section_index) = self
                    .translation
                    .task
                    .in_flight(id)
                    .map(|request| request.section_index)
                else {
                    return;
                };
                if let Some(task) = self.translation.task.in_flight(id) {
                    super::semantic_layout::translation_task_event(
                        task,
                        id,
                        "translation.batch_received",
                        serde_json::json!({"count":translations.len()}),
                    );
                }
                self.stage_translation_batch(section_index, translations);
            }
            TranslationTaskMessage::Complete(message) => {
                let Some(request) = self.translation.task.complete(message.id) else {
                    return;
                };
                match message.result {
                    Ok(()) => {
                        self.translation.clear_error();
                        self.queue_visible_section_translation();
                    }
                    Err(error)
                        if rebook_app_core::reading_ai::failure(
                            rebook_app_core::reading_ai::Kind::Translation,
                            &error,
                        ) == rebook_app_core::reading_ai::Failure::Interrupted =>
                    {
                        self.queue_visible_section_translation();
                    }
                    Err(error) => {
                        self.fail_translation_batch(&request);
                        if let Ok((provider, model)) = self.plugin_settings.translation_endpoint() {
                            crate::plugins::semantic_layout::translation_event(
                                provider,
                                model,
                                "translation.failed",
                                serde_json::json!({"book":self.book_id,"section_index":request.section_index,
                                    "blocks":request.blocks.iter().map(|block| serde_json::json!({"block_index":block.block_index,"segment_index":block.segment_index})).collect::<Vec<_>>(),
                                    "reason":error}),
                            );
                        }
                        let error = self.language.translation_error(&error);
                        self.error = Some(format!(
                            "{}: {error}",
                            self.language
                                .text("翻译正文失败", "Failed to translate book content")
                        ));
                        self.translation.show_error(error, Instant::now());
                    }
                }
            }
        }
    }

    pub(super) fn toggle_current_focus_structure(&mut self) {
        let keys = self.focus_structure_keys();
        if keys.is_empty() {
            return;
        }
        let mut candidates = Vec::new();
        for key in keys {
            let active = self.structure_source.is_active(&key);
            if active {
                candidates.push((key, true));
                continue;
            }
            match self.structure_source.can_structure(&key) {
                Ok(true) => candidates.push((key, false)),
                Ok(false) => continue,
                Err(error) => {
                    self.show_error(error);
                    return;
                }
            }
        }
        let Some(activate) = focus_structure_activation(&candidates) else {
            return;
        };
        let reflow_anchor =
            self.capture_focus_reflow_anchor(super::FocusReflowKind::ParagraphStructure);
        for (key, active) in candidates {
            if active == activate {
                continue;
            }
            if let Err(error) = self.structure_source.set_active(key, activate) {
                self.show_error(error);
                return;
            }
        }
        self.refresh_translation_view();
        self.focus_reflow_anchor = reflow_anchor;
    }

    pub(super) fn focus_structure_is_active(&self) -> bool {
        let keys = self.focus_structure_keys();
        !keys.is_empty() && keys.iter().all(|key| self.structure_source.is_active(key))
    }

    fn focus_structure_keys(&self) -> Vec<crate::plugins::ParagraphStructureKey> {
        let mut keys = Vec::new();
        for unit in self.focus_action_units() {
            for range in &unit.structure_ranges {
                let key = crate::plugins::ParagraphStructureKey {
                    section_index: unit.position.section_index,
                    node: range.start.node.clone(),
                };
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        keys
    }

    pub(crate) fn complete_toc_translation(&mut self, message: TocTranslationTaskMessage) {
        let Some(request) = self.translation.toc_task.complete(message.id) else {
            return;
        };
        match message.result {
            Ok(translations) => {
                self.accept_toc_titles(&request.toc_ids, &translations);
                self.translation.clear_error();
            }
            Err(error)
                if rebook_app_core::reading_ai::failure(
                    rebook_app_core::reading_ai::Kind::Contents,
                    &error,
                ) == rebook_app_core::reading_ai::Failure::Interrupted =>
            {
                self.queue_toc_translation();
            }
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    self.language
                        .text("翻译目录失败", "Failed to translate table of contents")
                ));
                self.translation.show_error(error, Instant::now());
            }
        }
    }

    pub(super) fn refresh_translation_view(&mut self) {
        self.media_preview.invalidate_content();
        let preserve_scroll_offset = self.is_scroll_mode() && self.scroll_viewport.is_some();
        match self.reader.refresh_source() {
            Ok(snapshot) => {
                self.apply_snapshot(
                    snapshot,
                    SnapshotEffects {
                        marks: MarkRetention::ClearSelectedHighlight,
                        ..SnapshotEffects::static_content_change()
                    },
                );
                if preserve_scroll_offset {
                    self.scroll_target_position = None;
                    self.scroll_viewport = None;
                }
            }
            Err(error) => self.translation.show_error(
                format!(
                    "{}: {error}",
                    self.language
                        .text("刷新翻译正文失败", "Failed to refresh translated content")
                ),
                Instant::now(),
            ),
        }
    }

    pub(super) fn current_translation_ranges(
        &mut self,
    ) -> Result<Vec<(usize, Vec<SourceRange>)>, rebook_reader::ReaderError> {
        // Translate in page-local coordinates, including a zoomed right page
        // or the two parts of a spread visible across a scroll boundary.
        let visible_sources = |page: &rebook_renderer::PageDisplayList, view: kurbo::Rect| {
            page.content_sources()
                .into_iter()
                .filter(|range| {
                    page.source_rects(std::slice::from_ref(range))
                        .iter()
                        .any(|r| !r.intersect(view).is_zero_area())
                })
                .collect::<Vec<_>>()
        };
        let view = self.pdf_zoom.visible_rect();
        if self.is_scroll_mode()
            && let Some((layout, viewport)) = self.scroll_section.as_ref().zip(self.scroll_viewport)
        {
            let padding = self.scroll_content_padding(viewport.size.y);
            let positions = layout.visible_pages(super::ScrollViewportState {
                offset_y: (viewport.offset_y - padding).max(0.0),
                size: viewport.size,
            });
            return Ok(layout
                .pages
                .iter()
                .enumerate()
                .filter(|(_, entry)| positions.contains(&entry.position))
                .map(|(i, entry)| {
                    let ranges = if let Some(view) =
                        view.filter(|_| entry.page.authored_paper().is_some())
                    {
                        let y = layout.page_tops[i] + padding
                            - viewport.offset_y
                            - layout.page_origins[i];
                        visible_sources(&entry.page, view - kurbo::Vec2::new(0., f64::from(y)))
                    } else {
                        entry.page.content_sources()
                    };
                    (entry.position.section_index, ranges)
                })
                .filter(|(_, ranges)| !ranges.is_empty())
                .collect());
        }
        if self.reader.current_page().authored_paper().is_some()
            && let Some(view) = view
        {
            return Ok(self
                .reader
                .current_spread_pages()?
                .into_iter()
                .map(|(position, page, x)| {
                    let local = view - kurbo::Vec2::new(f64::from(x), 0.);
                    (position.section_index, visible_sources(&page, local))
                })
                .filter(|(_, ranges)| !ranges.is_empty())
                .collect());
        }
        self.reader.current_visible_content_sources()
    }

    pub(super) fn set_translation_rendering(&mut self, enabled: bool) -> bool {
        if self.translation.render_enabled == enabled {
            return true;
        }
        if let Err(error) = self.translation_source.set_enabled(enabled) {
            self.translation.show_error(error, Instant::now());
            return false;
        }
        self.translation.render_enabled = enabled;
        if self.original_pdf() {
            // A delayed resize can still hold a page from the opposite display
            // state, including translated glyphs after translation is disabled.
            self.discard_prepared_layout();
            if self.semantic_layout.pending_viewport.is_some() {
                self.refresh_semantic_layout();
            }
        }
        true
    }
}

pub(super) fn append_linked_footnote_translation_ranges(
    source: &dyn BookSource,
    sections: &mut Vec<(usize, Vec<SourceRange>)>,
) {
    rebook_app_core::reading_text::append_linked_footnote_translation_ranges(source, sections);
}

fn paragraph_reference(
    section_index: usize,
    paragraph_index: usize,
    section_title: &str,
    node: &str,
    part_index: usize,
    text: &str,
    english: bool,
) -> ChatReference {
    let label = clip_chat_reference_text(text, 32);
    let excerpt = clip_chat_reference_text(text, 220);
    ChatReference {
        id: format!("paragraph:{section_index}:{node}:{part_index}"),
        kind: ChatReferenceKind::Paragraph,
        label,
        description: if english {
            format!("Paragraph {paragraph_index} · {section_title}")
        } else {
            format!("段落 {paragraph_index} · {section_title}")
        },
        link: chat_citation_link(section_index, Some(node)),
        excerpt: Some(excerpt),
    }
}

fn log_completed_chat(id: u64, response: &ChatResponse) {
    let summary = super::chat_markdown::diagnostic_summary(&response.content);
    crate::diagnostics::log(
        "chat.complete.ok",
        &[
            crate::diagnostics::Field::U64("id", id),
            crate::diagnostics::Field::Usize("response_chars", response.content.chars().count()),
            crate::diagnostics::Field::Usize("response_lines", response.content.lines().count()),
            crate::diagnostics::Field::Usize("render_blocks", summary.render_blocks),
            crate::diagnostics::Field::Usize("plain_fences", summary.plain_fenced_code),
            crate::diagnostics::Field::Usize("tables", summary.tables),
            crate::diagnostics::Field::Usize("emoji_like", summary.emoji_like),
            crate::diagnostics::Field::Usize("svg_previews", summary.svg_previews),
            crate::diagnostics::Field::Usize("mermaid_previews", summary.mermaid_previews),
            crate::diagnostics::Field::Usize("formulas", summary.formulas),
            crate::diagnostics::Field::Usize("citations", summary.citations),
        ],
    );
}

fn selection_reference(
    source: &dyn BookSource,
    ranges: &[SourceRange],
    selected_text: &str,
    english: bool,
) -> Option<ChatReference> {
    let range = ranges.first()?;
    let section_index = source
        .book()
        .sections
        .iter()
        .position(|section| section.id == range.start.spine)?;
    let section = source.parse_section(section_index).ok()?;
    let title = section_title(source, section_index, &section.blocks);
    Some(ChatReference {
        id: format!("selection:{section_index}:{}", range.start.node),
        kind: ChatReferenceKind::Paragraph,
        label: clip_chat_reference_text(selected_text, 32),
        description: if english {
            format!("Selected content · {title}")
        } else {
            format!("选中内容 · {title}")
        },
        link: chat_citation_link(section_index, Some(&range.start.node)),
        excerpt: (!selected_text.trim().is_empty())
            .then(|| clip_chat_reference_text(selected_text, 500)),
    })
}

fn focus_structure_activation(
    candidates: &[(crate::plugins::ParagraphStructureKey, bool)],
) -> Option<bool> {
    (!candidates.is_empty()).then(|| !candidates.iter().all(|(_, active)| *active))
}

type VisibleChatParagraph = (usize, String, usize, String);

fn visible_chat_paragraphs(fragments: Vec<ReaderVisibleTextFragment>) -> Vec<VisibleChatParagraph> {
    let mut paragraphs = Vec::<VisibleChatParagraph>::new();
    for fragment in fragments {
        for (part_index, part) in fragment.text.split("\n\n").enumerate() {
            let text = normalize_chat_reference_text(part);
            if text.chars().count() < 2 {
                continue;
            }
            let section_index = fragment.position.section_index;
            let node = fragment.range.start.node.clone();
            if let Some((_, _, _, combined)) = paragraphs.iter_mut().find(
                |(candidate_section, candidate_node, candidate_part, _)| {
                    *candidate_section == section_index
                        && *candidate_node == node
                        && *candidate_part == part_index
                },
            ) {
                combined.push(' ');
                combined.push_str(&text);
            } else {
                paragraphs.push((section_index, node, part_index, text));
            }
        }
    }
    paragraphs
}

fn normalize_chat_reference_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_chat_reference_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut clipped = value.chars().take(max_chars).collect::<String>();
    clipped.push_str("...");
    clipped
}

#[cfg(test)]
fn translated_toc_labels(
    toc_ids: &[String],
    translations: &[crate::plugins::BlockTranslation],
) -> std::collections::HashMap<String, String> {
    translations
        .iter()
        .filter_map(|translation| {
            let id = toc_ids.get(translation.block_index)?;
            (!translation.text.trim().is_empty()).then(|| (id.clone(), translation.text.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synced_pdf_refresh_coalesces_and_only_reopens_for_current_ready_result() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.format = rebook_formats::BookFormat::Pdf;
        reader.pdf_ocr.available = false;
        reader.refresh_synced_pdf_ocr();
        let job = reader.pdf_ocr.availability_task.active().unwrap().clone();
        reader.refresh_synced_pdf_ocr();
        assert_eq!(reader.pdf_ocr.availability_task.active(), Some(&job));
        let request = reader.pdf_ocr.availability_task.take_pending().unwrap();
        reader.complete_pdf_native(super::super::PdfNativeTaskMessage::Availability {
            book_id: reader.book_id.clone(),
            job: "old reader".into(),
            message: TaskResult {
                id: request.id,
                result: Ok(true),
            },
        });
        assert!(reader.reopen_requested.is_none());
        assert!(reader.pdf_ocr.availability_task.is_pending());
        reader.complete_pdf_native(super::super::PdfNativeTaskMessage::Availability {
            book_id: reader.book_id.clone(),
            job,
            message: TaskResult {
                id: request.id,
                result: Ok(false),
            },
        });
        assert!(reader.reopen_requested.is_none());
        assert!(!reader.pdf_ocr.availability_task.is_pending());
        reader.refresh_synced_pdf_ocr();
        let request = reader.pdf_ocr.availability_task.take_pending().unwrap();
        reader.complete_pdf_native(super::super::PdfNativeTaskMessage::Availability {
            book_id: reader.book_id.clone(),
            job: request.payload,
            message: TaskResult {
                id: request.id,
                result: Ok(true),
            },
        });
        assert_eq!(reader.reopen_requested, Some(reader.source_path.clone()));
        reader.pdf_ocr.available = true;
        reader.refresh_synced_pdf_ocr();
        assert!(!reader.pdf_ocr.availability_task.is_pending());
    }

    #[test]
    #[ignore = "requires TORTO_TEST_EXPIRED_NATIVE_BOOK; verifies selected local cache without changing it"]
    fn local_expired_native_does_not_refresh_from_other_ocr_result() {
        let id = std::env::var("TORTO_TEST_EXPIRED_NATIVE_BOOK").unwrap();
        assert_eq!(
            crate::plugins::pdf_native::selected(&id),
            crate::plugins::pdf_native::TextSource::Native
        );
        assert!(crate::plugins::pdf_native::open(&id).unwrap().is_none());
        assert!(crate::plugins::pdf_ocr_result_available(&id).unwrap());
        assert!(!crate::plugins::pdf_native::selected_result_available(&id).unwrap());
    }

    fn pasted_image() -> crate::plugins::chat_media::PendingChatImage {
        crate::plugins::chat_media::PendingChatImage::from_clipboard(1, 1, 1, vec![7; 4]).unwrap()
    }

    #[test]
    fn retired_rewrite_command_keeps_the_draft_and_never_queues_chat() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.chat.input = "/REWRITE simplify".into();
        reader.chat.pending_images.push(pasted_image());
        reader.send_chat();
        assert!(!reader.chat.task.is_pending());
        assert!(reader.chat.messages.is_empty());
        assert_eq!(
            reader.chat.error.as_deref(),
            Some("The rewrite command is disabled.")
        );
        assert_eq!(reader.chat.input, "/REWRITE simplify");
        assert_eq!(reader.chat.pending_images.len(), 1);
    }

    #[test]
    fn new_chat_resets_draft_and_rejects_old_paste_without_clearing_new_request() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let session_id = reader.chat.session_id;
        reader.chat.input = "old draft".into();
        reader.chat.pending_images.push(pasted_image());
        reader.chat.web_search_enabled = Some(true);
        let old = reader.chat.paste_task.begin(0);
        reader.chat.paste_task.take_pending();
        reader.start_new_chat();
        assert_ne!(reader.chat.session_id, session_id);
        assert!(reader.chat.input.is_empty());
        assert!(reader.chat.pending_images.is_empty());
        assert_eq!(reader.chat.web_search_enabled, Some(true));
        assert!(reader.chat.move_cursor_to_end);
        let current_session_id = reader.chat.session_id;
        let current = reader.chat.paste_task.begin(0);
        reader.chat.paste_task.take_pending();
        reader.complete_chat_paste(super::super::ChatPasteMessage {
            session_id,
            id: old,
            result: Ok(vec![pasted_image()]),
        });
        assert!(reader.chat.pending_images.is_empty());
        assert!(reader.chat.paste_task.is_pending());
        reader.complete_chat_paste(super::super::ChatPasteMessage {
            session_id: current_session_id,
            id: current,
            result: Ok(vec![pasted_image()]),
        });
        assert_eq!(reader.chat.pending_images.len(), 1);
        assert!(!reader.chat.paste_task.is_pending());
    }

    #[test]
    fn closed_book_paste_cannot_attach_to_another_reader() {
        let (old, _, _) = crate::reader::semantic_layout::tests::fixture();
        let (mut current, _, _) = crate::reader::semantic_layout::tests::fixture();
        current.complete_chat_paste(super::super::ChatPasteMessage {
            session_id: old.chat.session_id,
            id: 1,
            result: Ok(vec![pasted_image()]),
        });
        assert!(current.chat.pending_images.is_empty());
    }

    #[test]
    fn sending_waits_for_paste_without_consuming_the_draft() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.chat.input = "explain this".into();
        reader.chat.pending_images.push(pasted_image());
        reader.chat.paste_task.begin(1);
        reader.send_chat();
        assert_eq!(reader.chat.input, "explain this");
        assert_eq!(reader.chat.pending_images.len(), 1);
        assert!(reader.chat.messages.is_empty());
        assert!(!reader.chat.task.is_pending());
    }

    #[test]
    fn combined_book_and_paste_limit_preserves_draft_on_rejection() {
        struct ImageSource {
            book: Book,
            section: Section,
        }
        impl BookSource for ImageSource {
            fn book(&self) -> &Book {
                &self.book
            }
            fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
                Ok(self.section.clone())
            }
            fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
                Ok(Resource {
                    href: href.clone(),
                    media_type: "image/png".into(),
                    bytes: Arc::from(&b"captured but not decoded until sending"[..]),
                })
            }
        }
        let (mut reader, mut section, _) = crate::reader::semantic_layout::tests::fixture();
        reader.plugin_settings.providers[0].base_url = "http://127.0.0.1:9/v1".into();
        assert!(reader.plugin_settings.chat_endpoint().is_ok());
        let Block::Image(image) = section.blocks.last().unwrap() else {
            panic!()
        };
        let image = image.clone();
        section.blocks = (0..8)
            .map(|index| {
                let mut image = image.clone();
                image.href = PublicationUrl::parse(&format!("image-{index}.png")).unwrap();
                Block::Image(image)
            })
            .collect();
        reader.selection = Some(rebook_reader::ReaderSelection {
            ranges: vec![image.source.clone().unwrap()],
            text: "selected figures".into(),
            rects: Vec::new(),
        });
        reader.reading_mode = crate::preferences::ReadingMode::Classic;
        reader.source = Arc::new(ImageSource {
            book: reader.source.book().clone(),
            section,
        });
        reader.chat.input = "explain these images".into();
        reader.chat.pending_images.push(pasted_image());
        reader.send_chat();
        assert_eq!(reader.chat.input, "explain these images");
        assert_eq!(reader.chat.pending_images.len(), 1);
        assert!(reader.chat.messages.is_empty());
        assert!(!reader.chat.task.is_pending());
        assert!(
            reader.chat.error.as_ref().unwrap().contains('8'),
            "{:?}",
            reader.chat.error
        );
    }
    use crate::plugins::BlockTranslation;
    use rebook_publication::{
        BlockStyle, Book, Inline, LinkRole, Metadata, NoteBlock, NoteBlockKind, PublicationError,
        PublicationId, PublicationUrl, Resource, Section, SectionAnchor, SourceAnchor, SpineItem,
        SpineItemId, TextBlock, TextBlockKind, TextRun, TextStyle,
    };

    struct FootnoteTranslationSource {
        book: Book,
        sections: Vec<Section>,
    }

    impl BookSource for FootnoteTranslationSource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            self.sections
                .get(index)
                .cloned()
                .ok_or_else(|| PublicationError::ResourceNotFound(format!("section {index}")))
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }
    }

    #[test]
    fn toc_translations_are_mapped_by_their_stable_row_ids() {
        let ids = vec!["cover".into(), "chapter-1".into()];
        let labels = translated_toc_labels(
            &ids,
            &[
                BlockTranslation {
                    block_index: 1,
                    segment_index: None,
                    text: "第一章".into(),
                },
                BlockTranslation {
                    block_index: 99,
                    segment_index: None,
                    text: "ignored".into(),
                },
            ],
        );

        assert_eq!(labels.len(), 1);
        assert_eq!(labels.get("chapter-1").map(String::as_str), Some("第一章"));
    }

    #[test]
    fn focus_structure_batch_activates_until_every_candidate_is_active() {
        let key = |node: &str| crate::plugins::ParagraphStructureKey {
            section_index: 0,
            node: node.into(),
        };

        assert_eq!(focus_structure_activation(&[]), None);
        assert_eq!(
            focus_structure_activation(&[(key("one"), false), (key("two"), true)]),
            Some(true)
        );
        assert_eq!(
            focus_structure_activation(&[(key("one"), true), (key("two"), true)]),
            Some(false)
        );
    }

    #[test]
    fn visible_references_add_linked_note_ranges_to_the_translation_window() {
        let body_id = SpineItemId::new("body").unwrap();
        let notes_id = SpineItemId::new("notes").unwrap();
        let body_href = PublicationUrl::parse("body.xhtml").unwrap();
        let notes_href = PublicationUrl::parse("notes.xhtml").unwrap();
        let body_range = SourceRange {
            start: SourceAnchor {
                spine: body_id.clone(),
                node: "paragraph".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: body_id.clone(),
                node: "paragraph".into(),
                text_offset: 6,
            },
        };
        let first_note_range = SourceRange {
            start: SourceAnchor {
                spine: notes_id.clone(),
                node: "note-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: notes_id.clone(),
                node: "note-1".into(),
                text_offset: 10,
            },
        };
        let second_note_range = SourceRange {
            start: SourceAnchor {
                spine: notes_id.clone(),
                node: "note-1-more".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: notes_id.clone(),
                node: "note-1-more".into(),
                text_offset: 9,
            },
        };
        let text_block = |text: &str, source: SourceRange| TextBlock {
            kind: TextBlockKind::FootnoteDefinition,
            content: vec![Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: Some(source),
        };
        let body = Section {
            id: body_id.clone(),
            href: body_href.clone(),
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![
                    Inline::Text(TextRun {
                        text: "Body".into(),
                        style: TextStyle::default(),
                        link: None,
                    }),
                    Inline::Text(TextRun {
                        text: "1".into(),
                        style: TextStyle {
                            link_role: LinkRole::FootnoteReference,
                            ..TextStyle::default()
                        },
                        link: Some(PublicationUrl::parse("notes.xhtml#note-1").unwrap()),
                    }),
                ],
                style: BlockStyle::default(),
                source: Some(body_range.clone()),
            })],
            anchors: Vec::new(),
        };
        let notes = Section {
            id: notes_id.clone(),
            href: notes_href.clone(),
            blocks: vec![Block::Note(NoteBlock {
                kind: NoteBlockKind::Definition,
                blocks: vec![
                    Block::Text(text_block("1 First note", first_note_range.clone())),
                    Block::Text(text_block("More note", second_note_range.clone())),
                ],
                source: Some(SourceRange {
                    start: first_note_range.start.clone(),
                    end: second_note_range.end.clone(),
                }),
            })],
            anchors: vec![SectionAnchor {
                page_label: None,
                fragment: "note-1".into(),
                source: first_note_range.start.clone(),
            }],
        };
        let source = FootnoteTranslationSource {
            book: Book {
                id: PublicationId::new("footnote-translation-window").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: [(&body_id, &body_href), (&notes_id, &notes_href)]
                    .into_iter()
                    .map(|(id, href)| SpineItem {
                        id: id.clone(),
                        href: href.clone(),
                        media_type: "application/xhtml+xml".into(),
                        linear: true,
                        properties: Vec::new(),
                    })
                    .collect(),
                table_of_contents: Vec::new(),
            },
            sections: vec![body, notes],
        };
        let mut ranges = vec![(0, vec![body_range])];

        append_linked_footnote_translation_ranges(&source, &mut ranges);

        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[1], (1, vec![first_note_range, second_note_range]));
    }
}
