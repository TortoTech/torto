use rebook_layout::LayoutViewport;

use super::*;

#[derive(Clone)]
struct OpenRequest {
    book: LibraryBook,
    store: SyncStore,
    viewport: LayoutViewport,
    settings: Option<AppliedSettings>,
    started: std::time::Instant,
    initial_href: Option<rebook_publication::PublicationUrl>,
    initial_locator: Option<rebook_publication::LocatorV1>,
    before_open: Option<rebook_app_core::sync::ProgressSave>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Default)]
pub(super) struct Opening {
    pub(super) classic_sidebar: crate::reader::chrome::SidebarState,
    task: TaskSlot<OpenRequest>,
    shell: Option<super::opening_view::OpeningShell>,
    failed_request: Option<OpenRequest>,
    viewport: Option<LayoutViewport>,
    settings: Option<AppliedSettings>,
    resolved_viewport: Option<(u64, LayoutViewport)>,
    // Blocking preparation cannot be aborted once running. Keep one worker
    // alive and replace only the queued request while geometry/settings change.
    worker: Option<(u64, tokio::task::JoinHandle<()>)>,
    first_presentation: Option<(String, std::time::Instant)>,
}

pub(crate) type OpenTaskMessage = TaskResult<DesktopReader>;
pub(crate) struct OpenHeaderMessage {
    pub id: u64,
    pub viewport: LayoutViewport,
    pub mode: crate::preferences::ReadingMode,
    pub toc: Arc<[rebook_publication::TocEntry]>,
    pub title: Option<String>,
    pub pdf_toolbar: crate::reader::chrome::PdfToolbarState,
}

fn resolved_open_viewport(
    mut viewport: LayoutViewport,
    requested_mode: crate::preferences::ReadingMode,
    sidebar: crate::reader::chrome::SidebarState,
    classic: crate::reader::chrome::SidebarState,
    effective_mode: crate::preferences::ReadingMode,
) -> LayoutViewport {
    // The request already excludes the provisional sidebar. Resolve the final
    // reservation on the worker before any page is prepared, and acknowledge
    // that geometry in the header rather than restarting the whole book open.
    let full_width = viewport
        .width
        .saturating_add(sidebar.reserved_width(requested_mode).round() as u32);
    let effective = if requested_mode == effective_mode {
        sidebar
    } else {
        classic.for_mode(effective_mode)
    };
    viewport.width = full_width
        .saturating_sub(
            effective
                .constrained(full_width as f32)
                .reserved_width(effective_mode)
                .round() as u32,
        )
        .max(1);
    viewport
}

impl Opening {
    #[cfg(test)]
    pub(super) fn begin(&mut self, book: LibraryBook, store: SyncStore) {
        self.begin_at(book, store, std::time::Instant::now());
    }

    pub(super) fn begin_at(
        &mut self,
        book: LibraryBook,
        store: SyncStore,
        started: std::time::Instant,
    ) {
        // A duplicate external open during preparation must retain the worker. A second click on
        // the same book must not discard that work and queue a full cold open.
        // Geometry/account/settings changes supersede it through their own paths.
        if self.task.active().is_some_and(|request| {
            request.book.id == book.id && request.store.path() == store.path()
        }) {
            return;
        }
        self.cancel_task();
        self.first_presentation = None;
        crate::diagnostics::log(
            "reader.open_requested",
            &[
                crate::diagnostics::Field::Detail("book_id", &book.id),
                crate::diagnostics::Field::F32(
                    "prepare_request_ms",
                    started.elapsed().as_secs_f32() * 1000.0,
                ),
            ],
        );
        self.shell = Some(super::opening_view::OpeningShell::new(
            book.clone(),
            started,
            self.settings
                .as_ref()
                .map_or(crate::preferences::ReadingMode::Focus, |settings| {
                    settings.reading_mode
                }),
            self.classic_sidebar,
        ));
        self.failed_request = None;
        self.task.begin(OpenRequest {
            initial_href: None,
            initial_locator: None,
            before_open: None,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            book,
            store,
            viewport: self
                .viewport
                .unwrap_or_else(crate::reader::default_open_viewport),
            settings: self.settings.clone(),
            started,
        });
    }

    pub(super) fn save_before_open(&mut self, save: rebook_app_core::sync::ProgressSave) {
        if let Some(mut request) = self.task.active().cloned() {
            request.before_open = Some(save);
            self.queue_replacement(request);
        }
    }

    pub(super) fn pending_save(&self) -> Option<rebook_app_core::sync::ProgressSave> {
        self.task.active().or(self.failed_request.as_ref())?.before_open.clone()
    }

    pub(super) fn restore_locator(&mut self, locator: rebook_publication::LocatorV1) {
        if let Some(mut request) = self.task.active().cloned() {
            request.initial_locator = Some(locator);
            self.queue_replacement(request);
        }
    }

    fn cancel_task(&mut self) {
        self.resolved_viewport = None;
        if let Some(request) = self.task.active() {
            request
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.task.cancel();
    }

    fn queue_replacement(&mut self, mut request: OpenRequest) {
        self.cancel_task();
        request.cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.task.begin(request);
    }

    fn navigate(&mut self, href: rebook_publication::PublicationUrl) {
        if let Some(mut request) = self
            .task
            .active()
            .cloned()
            .or_else(|| self.failed_request.take())
        {
            if request.initial_href.as_ref() == Some(&href) && self.task.is_pending() {
                return;
            }
            request.initial_href = Some(href.clone());
            request.initial_locator = None;
            self.queue_replacement(request);
            if let Some(shell) = &mut self.shell {
                shell.header_title = shell
                    .toc
                    .as_deref()
                    .and_then(|toc| crate::reader::chrome::toc_label_for_href(toc, &href))
                    .map(str::to_owned);
                shell.target = Some(href);
                shell.error = None;
            }
        }
    }

    pub(super) fn cancel(&mut self) {
        self.cancel_task();
        self.shell = None;
        self.failed_request = None;
        self.first_presentation = None;
    }

    fn retry(&mut self) {
        if let Some(mut request) = self.failed_request.take() {
            request.started = Instant::now();
            request.settings = self.settings.clone();
            request.viewport = self.viewport.unwrap_or(request.viewport);
            if let Some(shell) = &mut self.shell {
                shell.error = None;
                shell.started = request.started;
                shell.shell_presented = false;
                shell.toc_presented = false;
            }
            self.queue_replacement(request);
        }
    }

    pub(super) fn update_viewport(&mut self, ui: &egui::Ui) {
        // Focus scrolls even if the last classic spread was paginated. Fixed
        // pages also fall back from Focus to scrolling, so resolving the book
        // format on the worker cannot change this height.
        let spread = self.settings.as_ref().map_or(rebook_layout::SpreadMode::Scroll, |settings| {
            crate::preferences::layout::ReadingLayout {
                mode: settings.reading_mode,
                spread: settings.spread,
            }.effective_spread()
        });
        let mut viewport = crate::reader::open_viewport(ui, spread);
        let reserved = if let Some(shell) = &mut self.shell {
            shell.sidebar = shell.sidebar.constrained(ui.max_rect().width());
            shell.sidebar.reserved_width(shell.mode)
        } else {
            let mode = self
                .settings
                .as_ref()
                .map_or(crate::preferences::ReadingMode::Focus, |settings| {
                    settings.reading_mode
                });
            self.classic_sidebar
                .constrained(ui.max_rect().width())
                .reserved_width(mode)
        };
        viewport.width = viewport
            .width
            .saturating_sub(reserved.round() as u32)
            .max(1);
        self.viewport = Some(viewport);
        if let Some(mut request) = self.task.active().cloned()
            && self
                .resolved_viewport
                .filter(|(id, _)| Some(*id) == self.task.active_id())
                .map_or(request.viewport, |(_, resolved)| resolved)
                != viewport
        {
            request.viewport = viewport;
            self.queue_replacement(request);
        }
    }

    pub(super) fn restart(&mut self, settings: &AppliedSettings, store: Option<SyncStore>) {
        self.settings = Some(settings.clone());
        if let Some(shell) = &mut self.shell {
            shell.set_mode(settings.reading_mode, self.classic_sidebar);
        }
        if let Some(request) = self.failed_request.as_mut() {
            if let Some(store) = store.as_ref() {
                request.store = store.clone();
                request.settings = Some(settings.clone());
            } else {
                self.cancel();
            }
        }
        if let Some(mut request) = self.task.active().cloned() {
            self.cancel_task();
            if let Some(store) = store {
                request.store = store;
                request.settings = Some(settings.clone());
                request.cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
                self.task.begin(request);
            } else {
                self.cancel();
            }
        }
    }

    fn accept_header(
        &mut self,
        message: OpenHeaderMessage,
    ) -> Option<(String, Arc<[rebook_publication::TocEntry]>)> {
        if self.task.active_id() != Some(message.id) {
            return None;
        }
        let shell = self.shell.as_mut()?;
        shell.set_effective_mode(message.mode, self.classic_sidebar);
        shell.toc = Some(message.toc.clone());
        shell.header_title = message.title;
        shell.pdf_toolbar = message.pdf_toolbar;
        self.resolved_viewport = Some((message.id, message.viewport));
        Some((shell.book.id.clone(), message.toc))
    }

    fn take_pending(&mut self) -> Option<crate::async_task::PendingTask<OpenRequest>> {
        if self.worker.is_some() {
            return None;
        }
        self.task.take_pending()
    }

    fn complete(&mut self, id: u64) -> Option<OpenRequest> {
        if self
            .worker
            .as_ref()
            .is_some_and(|(worker_id, _)| *worker_id == id)
        {
            self.worker = None;
        }
        self.task.complete(id)
    }

    pub(super) fn spawn(
        &mut self,
        fonts: Arc<[Blob<u8>]>,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        let Some(request) = self.take_pending() else {
            return;
        };
        let id = request.id;
        let (requested_mode, sidebar) = self.shell.as_ref().map_or(
            (crate::preferences::ReadingMode::Focus, self.classic_sidebar),
            |shell| (shell.mode, shell.sidebar),
        );
        let classic_sidebar = self.classic_sidebar;
        let proxy = proxy.clone();
        let header_proxy = proxy.clone();
        let worker = runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let request = request.payload;
                let worker_started = std::time::Instant::now();
                crate::diagnostics::log(
                    "reader.open_worker",
                    &[
                        crate::diagnostics::Field::Detail("book_id", &request.book.id),
                        crate::diagnostics::Field::F32(
                            "queue_ms",
                            request.started.elapsed().as_secs_f32() * 1000.0,
                        ),
                    ],
                );
                if request.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    return Err("superseded book open".to_owned());
                }
                // PDF mode changes remap the stored locator while opening. Flush
                // the previous reader here, before loading or protecting it.
                if let Some(save) = request.before_open {
                    save.save().map_err(|error| error.to_string())?;
                }
                let cache_book = request.book.clone();
                let mut cached_toc = cache_book.cached_toc.clone();
                let cancelled = request.cancelled.clone();
                let mut reader = crate::reader::open_reader_staged(
                    &request.book.path,
                    fonts,
                    Some(BookDisplayMetadata::from(&request.book)),
                    request.book.cover_path,
                    request.store,
                    request.viewport,
                    request.initial_href.as_ref(),
                    request.initial_locator.as_ref(),
                    move |toc, mode, title, pdf_toolbar, viewport| {
                        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                            return None;
                        }
                        let viewport = resolved_open_viewport(
                            viewport,
                            requested_mode,
                            sidebar,
                            classic_sidebar,
                            mode,
                        );
                        let _ = header_proxy.send_event(
                            crate::platform::UserEvent::ShelfOpenHeader(OpenHeaderMessage {
                                id,
                                viewport,
                                mode,
                                toc: toc.clone(),
                                title,
                                pdf_toolbar,
                            }),
                        );
                        if cached_toc.as_deref() != Some(toc.as_ref()) {
                            match crate::library::cache_book_toc(&cache_book, &toc) {
                                Ok(()) => cached_toc = Some(toc),
                                Err(error) => tracing::warn!(%error, "failed to cache library TOC"),
                            }
                        }
                        (!cancelled.load(std::sync::atomic::Ordering::Acquire)).then_some(viewport)
                    },
                )
                .map_err(|error| error.to_string())?;
                if let Some(settings) = request.settings {
                    reader.apply_global_settings(&settings);
                }
                crate::diagnostics::log(
                    "reader.open_prepared",
                    &[
                        crate::diagnostics::Field::Detail("book_id", &request.book.id),
                        crate::diagnostics::Field::F32(
                            "worker_ms",
                            worker_started.elapsed().as_secs_f32() * 1000.0,
                        ),
                        crate::diagnostics::Field::F32(
                            "elapsed_ms",
                            request.started.elapsed().as_secs_f32() * 1000.0,
                        ),
                    ],
                );
                Ok(reader)
            })
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
            let _ = proxy.send_event(crate::platform::UserEvent::ShelfOpen(OpenTaskMessage {
                id: request.id,
                result,
            }));
        });
        self.worker = Some((id, worker));
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.cancel_task();
        if let Some((_, worker)) = self.worker.take() {
            worker.abort();
        }
    }
}

impl ShelfFeature {
    pub(crate) fn remember_reader_sidebar(&mut self, sidebar: crate::reader::chrome::SidebarState) {
        self.reader_ui.remember_sidebar(sidebar);
        self.pane.opening.classic_sidebar = self.reader_ui.classic();
    }
    pub(crate) fn opening_error(&self) -> Option<&str> {
        self.pane.opening
            .shell
            .as_ref()
            .and_then(|shell| shell.error.as_deref())
    }

    pub(crate) fn opening_visible(&self) -> bool {
        self.pane.opening.shell.is_some()
    }
    pub(crate) fn opening_drawn(&self) -> bool {
        self.pane.opening.shell.as_ref().is_some_and(|shell| shell.drawn)
    }

    pub(crate) fn complete_open_header(&mut self, message: OpenHeaderMessage) {
        if let Some((book_id, toc)) = self.pane.opening.accept_header(message) {
            self.shelf.library.adopt_cached_toc(&book_id, toc);
        }
    }

    pub(crate) fn opening_ui(&mut self, ui: &mut egui::Ui, blocked: bool) {
        self.pane.covers.begin_frame(ui.ctx());
        let action = self.pane.opening.shell.as_mut().and_then(|shell| {
            shell.ui(
                ui,
                &mut self.pane.covers,
                self.language,
                &self
                    .pane.opening
                    .settings
                    .as_ref()
                    .map(|settings| settings.shortcuts.clone())
                    .unwrap_or_default(),
                blocked,
            )
        });
        if let Some(shell) = &self.pane.opening.shell
            && shell.mode == crate::preferences::ReadingMode::Classic
        {
            self.reader_ui.remember_sidebar(shell.sidebar);
            self.pane.opening.classic_sidebar = self.reader_ui.classic();
        }
        // A pinned sidebar toggle changes the worker's initial content width.
        // Replace preparation before accepting any result for the old geometry.
        self.pane.opening.update_viewport(ui);
        match action {
            Some(super::opening_view::Action::Back) => {
                self.pane.opening.cancel();
                self.resume();
                ui.ctx().request_repaint();
            }
            Some(super::opening_view::Action::Retry) => {
                self.pane.opening.retry();
                ui.ctx().request_repaint();
            }
            Some(super::opening_view::Action::Navigate(href)) => self.pane.opening.navigate(href),
            None => {}
        }
    }

    pub(crate) fn record_open_presentation(&mut self, ready: bool) {
        if let Some(shell) = &mut self.pane.opening.shell
            && shell.chrome_drawn()
        {
            for (event, recorded, available) in [
                (
                    "reader.open_shell_presented",
                    &mut shell.shell_presented,
                    true,
                ),
                (
                    "reader.open_toc_presented",
                    &mut shell.toc_presented,
                    shell.toc.is_some() && shell.sidebar.open,
                ),
            ] {
                if available && !*recorded {
                    *recorded = true;
                    crate::diagnostics::log(
                        event,
                        &[
                            crate::diagnostics::Field::Detail("book_id", &shell.book.id),
                            crate::diagnostics::Field::F32(
                                "elapsed_ms",
                                shell.started.elapsed().as_secs_f32() * 1000.0,
                            ),
                        ],
                    );
                }
            }
        }
        if ready && let Some((book_id, started)) = self.pane.opening.first_presentation.take() {
            crate::diagnostics::log(
                "reader.open_presented",
                &[
                    crate::diagnostics::Field::Detail("book_id", &book_id),
                    crate::diagnostics::Field::F32(
                        "elapsed_ms",
                        started.elapsed().as_secs_f32() * 1000.0,
                    ),
                ],
            );
        }
    }

    pub(crate) fn update_open_viewport(&mut self, ui: &egui::Ui) {
        if let Some(shell) = &mut self.pane.opening.shell {
            shell.drawn = false;
        }
        self.pane.opening.update_viewport(ui);
    }

    pub(crate) fn complete_open(
        &mut self,
        message: OpenTaskMessage,
        runtime: &tokio::runtime::Runtime,
    ) -> bool {
        let Some(request) = self.pane.opening.complete(message.id) else {
            runtime.spawn_blocking(move || drop(message));
            return false;
        };
        if !self
            .shelf
            .library
            .books()
            .iter()
            .any(|book| book.id == request.book.id)
        {
            self.pane.opening.cancel();
            runtime.spawn_blocking(move || drop(message));
            return false;
        }
        match message.result {
            Ok(mut reader) => {
                if let Some(shell) = self.pane.opening.shell.take() {
                    reader.adopt_opening_chrome(
                        shell.mode,
                        shell.sidebar,
                        self.pane.opening.classic_sidebar,
                    );
                }
                crate::diagnostics::log(
                    "reader.open_accepted",
                    &[
                        crate::diagnostics::Field::Detail("book_id", &request.book.id),
                        crate::diagnostics::Field::F32(
                            "elapsed_ms",
                            request.started.elapsed().as_secs_f32() * 1000.0,
                        ),
                    ],
                );
                self.pane.opening.first_presentation = Some((request.book.id.clone(), request.started));
                let opened_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX);
                self.read_activity.record(
                    request.store,
                    request.book.id.clone(),
                    reader.progress_locator(),
                    opened_ms,
                );
                self.refresh_read_activity();
                self.pane.covers.suspend();
                self.pane.pending_reader = Some(reader);
                self.last_opened_book_id = Some(request.book.id);
                self.shelf.error = None;
                self.shelf.error_dismiss_at = None;
                true
            }
            Err(error) => {
                self.pane.opening.failed_request = Some(request);
                if let Some(shell) = &mut self.pane.opening.shell {
                    shell.error = Some(error);
                }

                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_pdf_mode_keeps_one_worker_but_real_resizes_replace_it() {
        use crate::preferences::ReadingMode;
        let store = store();
        let mut opening = Opening::default();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| opening.update_viewport(ui),
        );
        output.textures_delta.clear();
        request(&mut opening, "pdf", &store);
        let first = opening.take_pending().unwrap();
        let sidebar = opening.classic_sidebar;
        let resolved = resolved_open_viewport(
            first.payload.viewport,
            ReadingMode::Focus,
            sidebar.for_mode(ReadingMode::Focus),
            sidebar,
            ReadingMode::Classic,
        );
        assert_eq!(resolved.width, 1200 - sidebar.width.round() as u32);
        opening.accept_header(OpenHeaderMessage {
            id: first.id,
            viewport: resolved,
            mode: ReadingMode::Classic,
            title: None,
            toc: Arc::from([]),
            pdf_toolbar: Default::default(),
        });
        for (width, should_replace) in [(1200.0, false), (1100.0, true)] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 800.0),
                    )),
                    ..Default::default()
                },
                |ui| opening.update_viewport(ui),
            );
            output.textures_delta.clear();
            assert_eq!(opening.task.active_id() != Some(first.id), should_replace);
        }
        assert!(
            first
                .payload
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }

    fn request(opening: &mut Opening, id: &str, store: &SyncStore) {
        opening.begin(
            LibraryBook {
                cached_toc: None,
                id: id.into(),
                title: id.into(),
                authors: vec![],
                file_name: format!("{id}.epub"),
                path: PathBuf::from(format!("{id}.epub")),
                cover_path: None,
                added_at: 0,
            },
            store.clone(),
        );
    }

    fn store() -> SyncStore {
        SyncStore::open_at(
            std::env::temp_dir().join(format!("torto-open-{}.sqlite3", uuid::Uuid::new_v4())),
            "open-test",
        )
        .unwrap()
    }

    #[test]
    fn closing_one_reader_cancels_only_its_own_pending_open() {
        let store = store();
        let mut first = Opening::default();
        let mut other = Opening::default();
        request(&mut first, "first", &store);
        request(&mut other, "other", &store);
        let a = first.take_pending().unwrap();
        let b = other.take_pending().unwrap();
        drop(first);
        assert!(a.payload.cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert!(!b.payload.cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert!(other.complete(a.id).is_none());
        assert_eq!(other.complete(b.id).unwrap().book.id, "other");
    }

    #[test]
    fn opening_layout_uses_visible_pinned_sidebar_width_and_rejects_old_geometry() {
        use crate::preferences::ReadingMode;
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let first = opening.take_pending().unwrap();
        let ctx = egui::Context::default();
        for (mode, open, pinned, width) in [
            (ReadingMode::Classic, false, true, 1200),
            (ReadingMode::Classic, true, true, 890),
            (ReadingMode::Classic, true, false, 1200),
            (ReadingMode::Focus, true, false, 1200),
        ] {
            let shell = opening.shell.as_mut().unwrap();
            shell.mode = mode;
            shell.sidebar = crate::reader::chrome::SidebarState {
                open,
                pinned,
                width: 310.0,
            };
            shell.drawn = true;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200.0, 800.0),
                    )),
                    ..Default::default()
                },
                |ui| opening.update_viewport(ui),
            );
            output.textures_delta.clear();
            assert_eq!(opening.task.active().unwrap().viewport.width, width);
            assert!(opening.shell.as_ref().unwrap().drawn);
        }
        assert!(opening.complete(first.id).is_none());
        let active = opening.task.active_id().unwrap();
        let sidebar = opening.shell.as_ref().unwrap().sidebar;
        opening.accept_header(OpenHeaderMessage {
            pdf_toolbar: Default::default(),
            viewport: crate::reader::default_open_viewport(),
            id: active,
            title: None,
            mode: ReadingMode::Focus,
            toc: Arc::from([]),
        });
        assert_eq!(opening.shell.as_ref().unwrap().sidebar, sidebar);
    }

    #[test]
    fn retry_retains_temporary_sidebar_and_selected_chapter() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let href = rebook_publication::PublicationUrl::parse("chapter.xhtml#target").unwrap();
        opening.navigate(href.clone());
        let failed = opening.take_pending().unwrap();
        opening.failed_request = opening.complete(failed.id);
        opening.shell.as_mut().unwrap().sidebar.open = true;
        opening.shell.as_mut().unwrap().error = Some("failed".into());
        opening.retry();
        assert!(opening.shell.as_ref().unwrap().sidebar.open);
        assert!(opening.shell.as_ref().unwrap().error.is_none());
        assert_eq!(
            opening.take_pending().unwrap().payload.initial_href,
            Some(href)
        );
    }

    #[test]
    fn progress_save_survives_reopen_replacement_and_retry() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let locator = rebook_publication::LocatorV1::at_start(
            rebook_publication::PublicationId::new("book").unwrap(),
            rebook_publication::PublicationUrl::parse("chapter.xhtml#current").unwrap(),
        );
        store.wake().protect_progress("book");
        store.wake().allow_progress("book");
        opening.save_before_open(store.prepare_progress_save("book", locator.clone()).unwrap());
        opening.restore_locator(locator.clone());
        let failed = opening.take_pending().unwrap();
        opening.failed_request = opening.complete(failed.id);
        assert!(opening.pending_save().is_some());
        opening.retry();
        let retry = opening.take_pending().unwrap();
        retry.payload.before_open.unwrap().save().unwrap();
        assert_eq!(store.load_progress("book").unwrap().unwrap().locator, locator);
    }

    #[test]
    fn font_reopen_locator_survives_retry_and_explicit_navigation_supersedes_it() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let locator = rebook_publication::LocatorV1::at_start(
            rebook_publication::PublicationId::new("book").unwrap(),
            rebook_publication::PublicationUrl::parse("chapter.xhtml#current").unwrap(),
        );
        opening.restore_locator(locator.clone());
        let failed = opening.take_pending().unwrap();
        assert_eq!(failed.payload.initial_locator, Some(locator.clone()));
        opening.failed_request = opening.complete(failed.id);
        opening.retry();
        assert_eq!(opening.task.active().unwrap().initial_locator, Some(locator));
        opening.navigate(rebook_publication::PublicationUrl::parse("other.xhtml#target").unwrap());
        let latest = opening.take_pending().unwrap();
        assert!(latest.payload.initial_locator.is_none());
        assert_eq!(latest.payload.initial_href.unwrap().to_string(), "other.xhtml#target");
    }

    #[test]
    fn repeated_click_keeps_the_running_open_and_its_completion() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "same", &store);
        let first = opening.take_pending().unwrap();
        let started = first.payload.started;
        opening.worker = Some((first.id, runtime.spawn(std::future::pending())));
        request(&mut opening, "same", &store);
        request(&mut opening, "same", &store);
        assert_eq!(opening.task.active().unwrap().started, started);
        assert!(opening.take_pending().is_none());
        opening.worker.as_ref().unwrap().1.abort();
        assert_eq!(opening.complete(first.id).unwrap().book.id, "same");
        assert!(opening.take_pending().is_none());
    }

    #[test]
    fn replacement_waits_for_blocking_preparation_and_rejects_its_result() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "first", &store);
        let first = opening.take_pending().unwrap();
        opening.worker = Some((first.id, runtime.spawn(std::future::pending())));
        request(&mut opening, "second", &store);
        request(&mut opening, "latest", &store);
        assert!(opening.take_pending().is_none());
        assert_eq!(opening.task.active().unwrap().book.id, "latest");
        let (_, worker) = opening.worker.as_ref().unwrap();
        worker.abort(); // End this stand-in for the completed blocking worker.
        assert!(opening.complete(first.id).is_none());
        let latest = opening.take_pending().unwrap();
        assert_eq!(latest.payload.book.id, "latest");
        assert_eq!(opening.complete(latest.id).unwrap().book.id, "latest");
    }

    #[test]
    fn cancel_rejects_completion_and_geometry_updates_keep_only_latest_request() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "first", &store);
        let first = opening.take_pending().unwrap();
        opening.cancel();
        assert!(opening.complete(first.id).is_none());
        assert!(opening.task.active().is_none());
        request(&mut opening, "second", &store);
        let ctx = egui::Context::default();
        for width in [1200.0, 1000.0, 800.0] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 700.0),
                    )),
                    ..Default::default()
                },
                |ui| opening.update_viewport(ui),
            );
            output.textures_delta.clear();
        }
        let latest = opening.take_pending().unwrap();
        assert_eq!(latest.payload.viewport.width, 800);
        assert_eq!(Some(latest.payload.viewport), opening.viewport);
        assert_eq!(latest.payload.book.id, "second");
    }
    #[test]
    fn shell_is_immediate_and_cancelled_workers_cannot_restore_it() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "first", &store);
        assert_eq!(opening.shell.as_ref().unwrap().book.id, "first");
        assert!(opening.worker.is_none());
        let first = opening.take_pending().unwrap();
        opening.cancel();
        assert!(
            first
                .payload
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(opening.shell.is_none());
        assert!(opening.complete(first.id).is_none());
    }

    #[test]
    fn toc_navigation_coalesces_to_latest_target_and_keeps_the_shell() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let first = opening.take_pending().unwrap();
        let first_href = rebook_publication::PublicationUrl::parse("chapter.xhtml#first").unwrap();
        let latest_href =
            rebook_publication::PublicationUrl::parse("chapter.xhtml#latest").unwrap();
        opening.navigate(first_href);
        let middle_cancelled = opening.task.active().unwrap().cancelled.clone();
        opening.navigate(latest_href.clone());
        assert!(middle_cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert!(
            first
                .payload
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(opening.complete(first.id).is_none());
        let latest = opening.take_pending().unwrap();
        assert_eq!(latest.payload.initial_href, Some(latest_href.clone()));
        assert_eq!(opening.shell.as_ref().unwrap().target, Some(latest_href));
        assert_eq!(latest.payload.started, first.payload.started);
        assert!(
            !latest
                .payload
                .cancelled
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }
    #[test]
    fn choosing_a_chapter_after_failure_retries_inside_the_reader_shell() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "book", &store);
        let failed = opening.take_pending().unwrap();
        opening.failed_request = opening.complete(failed.id);
        opening.shell.as_mut().unwrap().error = Some("chapter failed".into());
        let target = rebook_publication::PublicationUrl::parse("another.xhtml#start").unwrap();
        opening.failed_request.as_mut().unwrap().initial_href = Some(target.clone());
        opening.navigate(target.clone());
        assert!(opening.failed_request.is_none());
        assert!(opening.shell.as_ref().unwrap().error.is_none());
        assert_eq!(
            opening.take_pending().unwrap().payload.initial_href,
            Some(target)
        );
    }

    #[test]
    fn headers_are_rejected_after_book_target_or_cancel_changes() {
        let store = store();
        let mut opening = Opening::default();
        request(&mut opening, "old", &store);
        let first = opening.take_pending().unwrap();
        request(&mut opening, "new", &store);
        let toc: Arc<[rebook_publication::TocEntry]> = vec![rebook_publication::TocEntry {
            label: "New chapter".into(),
            href: None,
            children: vec![],
        }]
        .into();
        assert!(
            opening
                .accept_header(OpenHeaderMessage {
                    pdf_toolbar: Default::default(),
                    viewport: crate::reader::default_open_viewport(),
                    id: first.id,
                    title: Some("Stale chapter".into()),
                    mode: crate::preferences::ReadingMode::Focus,
                    toc: toc.clone()
                })
                .is_none()
        );
        assert!(opening.shell.as_ref().unwrap().toc.is_none());
        assert!(opening.shell.as_ref().unwrap().header_title.is_none());
        let current = opening.task.active_id().unwrap();
        assert!(
            opening
                .accept_header(OpenHeaderMessage {
                    pdf_toolbar: Default::default(),
                    viewport: crate::reader::default_open_viewport(),
                    id: current,
                    title: Some("Current chapter".into()),
                    mode: crate::preferences::ReadingMode::Focus,
                    toc: toc.clone()
                })
                .is_some()
        );
        assert_eq!(
            opening.shell.as_ref().unwrap().toc.as_deref(),
            Some(toc.as_ref())
        );
        assert_eq!(
            opening.shell.as_ref().unwrap().header_title.as_deref(),
            Some("Current chapter")
        );
        opening.cancel();
        assert!(
            opening
                .accept_header(OpenHeaderMessage {
                    pdf_toolbar: Default::default(),
                    viewport: crate::reader::default_open_viewport(),
                    id: current,
                    title: None,
                    toc,
                    mode: crate::preferences::ReadingMode::Focus
                })
                .is_none()
        );
    }
}
