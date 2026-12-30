pub(crate) mod window_chrome;
mod fonts;

use std::path::Path;
use std::sync::Arc;

use peniko::Blob;

use crate::library::LocalLibrary;
use crate::platform::UserEvent;
use crate::preferences::{AppTheme, InterfaceTypography};
use crate::reader::{
    ChatStreamMessage, ChatTaskMessage, PdfOcrTaskMessage, PdfTocTaskMessage, SearchTaskMessage,
    TocTranslationTaskMessage, TranslationTaskMessage,
};
use crate::reader::{DesktopReader, ReaderFramePlan, ReaderPageTexture, ReaderScene};
use crate::settings::{SettingsFeature, settings_overlay};
use crate::shelf::{ShelfFeature, ShelfImportTaskMessage, SyncProgressMessage, SyncTaskMessage};

/// Window-local presentation, kept separate from the process-wide library,
/// preferences, sync service, font discovery and updater.
#[derive(Default)]
pub(crate) struct WindowView {
    pub(crate) key: crate::platform::WindowKey,
    pub(crate) focused: bool,
    pub(crate) back_to_shelf: bool,
    pub(crate) presented: bool,
    font_notice_dismissed: Option<u64>,
    reopen_text_settings_open: bool,
    reading_panel_restore: Option<crate::reader::PanelRestore>,
    reader: Option<DesktopReader>,
    feedback: crate::feedback::FeedbackFeature,
    applied_settings_revision: u64,
    pending_reader_notice: Option<String>,
    pending_reader_error: Option<String>,
    cloud_resume:Option<(String,rebook_app_core::sync::ResumeOffer,std::time::Instant)>,
    cloud_resume_check:bool,
    cloud_resume_accept:Option<(String,rebook_app_core::sync::ResumeOffer)>,
    fullscreen_toggle_requested: bool,
    memory_sample: Option<(std::time::Instant, bool)>,
    memory_peak: usize,
}

pub(crate) struct DesktopApp {
    view: Box<WindowView>,
    settings_owner: crate::platform::WindowKey,
    fonts: crate::fonts::FontService,
    pending_font_apply: Option<(String, crate::settings::ReaderSettingsChange)>,
    pending_custom_font_import: Option<crate::fonts::CustomImportTarget>,
    shelf: ShelfFeature,
    settings: SettingsFeature,
    cloud_resume_history: rebook_app_core::sync::ResumeNoticeHistory,
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    updater: crate::updater::DesktopUpdater,
}

impl WindowView {
    pub(crate) fn editing_reading_theme(&self) -> bool {
        self.reopen_text_settings_open || self.reader.as_ref().is_some_and(DesktopReader::is_text_settings_open)
    }

    pub(crate) fn dismiss_reading_panel(&mut self) {
        self.reopen_text_settings_open = false;
        if let Some(reader) = &mut self.reader {
            reader.dismiss_reading_panel();
        }
    }
    pub(crate) fn new(key: crate::platform::WindowKey) -> Box<Self> {
        let mut view = Box::<Self>::default();
        view.key = key;
        view
    }
}

impl DesktopApp {
    pub(crate) fn swap_view(&mut self, other: &mut Box<WindowView>, pane: &mut Box<crate::shelf::ReaderPane>) {
        self.shelf.swap_pane(pane);
        std::mem::swap(&mut self.view, other);
    }

    pub(crate) fn take_launch(&mut self) -> Option<(crate::library::LibraryBook, crate::shelf::OpenTarget)> {
        self.shelf.take_launch()
    }

    pub(crate) fn start_reader(&mut self, book: crate::library::LibraryBook) {
        self.view.applied_settings_revision = self.settings.revision();
        self.shelf.start_reader(book, self.settings.applied());
    }

    pub(crate) fn has_reader(&self) -> bool { self.view.reader.is_some() }

    pub(crate) fn shelf_return_requested(&self) -> bool { self.view.back_to_shelf }

    pub(crate) fn editing_reading_theme(&self) -> bool {
        self.view.editing_reading_theme()
    }

    pub(crate) fn dismiss_reading_panel(&mut self) {
        self.view.dismiss_reading_panel();
    }

    pub(crate) fn finish_shelf_reader(&mut self, book_id: &str, runtime: &tokio::runtime::Runtime) {
        debug_assert_eq!(self.view.key, crate::platform::SHELF);
        self.remember_reader_sidebar();
        let pending = self.shelf.leave_shelf_reader(book_id);
        let reader = self.view.reader.take();
        self.view.back_to_shelf = false;
        self.view.presented = false;
        self.view.cloud_resume = None;
        self.view.cloud_resume_accept = None;
        self.view.cloud_resume_check = false;
        self.view.reading_panel_restore = None;
        self.view.reopen_text_settings_open = false;
        self.view.pending_reader_notice = None;
        self.view.pending_reader_error = None;
        self.pending_font_apply = None;
        runtime.spawn_blocking(move || drop((reader, pending)));
    }

    pub(crate) fn reader_closed(&mut self, id: &str, key: crate::platform::WindowKey) {
        if self.settings_owner == key { self.settings_owner = crate::platform::SHELF; }
        self.shelf.reader_closed(id);
    }

    pub(crate) fn report_open_error(&mut self, message: String) { self.shelf.open_error(message); }

    fn settings_visible(&self) -> bool {
        self.settings_owner == self.view.key && self.settings.is_open()
    }

    pub(crate) fn revision(&self) -> (u64, crate::platform::WindowKey) {
        (self.settings.revision(), self.settings_owner)
    }

    pub(crate) fn refresh_synced_reader(&mut self, completed: bool) {
        self.view.cloud_resume_check = self.view.focused;
        if completed && let Some(reader) = self.view.reader.as_mut() {
            reader.refresh_synced_pdf_ocr();
        }
    }

    pub(crate) fn close_failed(&mut self, error: Option<String>) {
        self.view.back_to_shelf = false;
        if let Some(reader) = &mut self.view.reader {
            reader.exit_requested = false;
            if let Some(error) = error { reader.report_settings_error(error); }
        }
    }

    pub(crate) fn release_offscreen_covers(&mut self, ctx: &egui::Context) -> Vec<egui::TextureId> {
        self.shelf.reader_cover_cache().release_offscreen(ctx)
    }

    pub(crate) fn feedback_accepts_paste(&self) -> bool {
        self.view.feedback.accepts_images()
    }

    pub(crate) fn paste_feedback_images(&mut self) {
        self.view.feedback.paste_images();
    }

    pub(crate) fn complete_feedback_images(&mut self, message: crate::feedback::screenshots::Message) {
        self.view.feedback.complete_images(message);
    }
    pub(crate) fn complete_feedback_preview(&mut self, message: crate::feedback::screenshots::PreviewMessage) {
        self.view.feedback.complete_preview(message);
    }
    pub(crate) fn sync_lifecycle(&mut self,foreground:bool) {
        if foreground && !self.view.focused {
            rebook_app_core::preferences::refresh_desktop_languages();
        }
        self.view.focused = foreground;
        if foreground {
            if let Some(reader) = &mut self.view.reader {
                reader.activate_sync_reader();
                reader.resume_after_focus();
            } else {
                self.shelf.focus_book(None);
            }
        }
        self.shelf.sync_lifecycle(foreground);
    }
    pub(crate) fn shutdown_sync(&mut self) -> Option<crate::shelf::SyncTask> {
        self.shelf.shutdown_sync()
    }
    pub(crate) fn complete_cloud_resume(&mut self,account:String,offer:Option<rebook_app_core::sync::ResumeOffer>) {
        if !self.settings.applied().sync_settings.enabled||account!=crate::sync::account_key(&self.settings.applied().sync_settings){return;}
        if let Some(offer)=offer
            && !self.cloud_resume_history.contains(&account, &offer)
            && self.view.reader.as_ref().is_some_and(|reader|reader.cloud_resume_matches(&offer)) {
            self.view.cloud_resume=Some((account,offer,std::time::Instant::now()+std::time::Duration::from_secs(5)));
        }
    }
    pub(crate) fn accept_cloud_resume(&mut self,account:String,offer:Option<rebook_app_core::sync::ResumeOffer>) {
        if !self.settings.applied().sync_settings.enabled||account!=crate::sync::account_key(&self.settings.applied().sync_settings){return;}
        if let Some(offer)=offer&&let Some(reader)=&mut self.view.reader {reader.resume_cloud_progress(&offer);}
    }
    pub(crate) fn startup_error(&self) -> Option<&str> {
        self.view.pending_reader_error
            .as_deref()
            .or_else(|| self.shelf.startup_error())
            .or_else(|| self.view.reader.as_ref().and_then(DesktopReader::startup_error))
    }
    pub(crate) fn new(library: LocalLibrary, reader_fonts: Arc<[Blob<u8>]>) -> Self {
        let settings = SettingsFeature::new();
        crate::diagnostics::startup_step("settings_ms");
        let mut shelf = ShelfFeature::new(library, reader_fonts);
        shelf.apply_global_settings(settings.applied());
        crate::diagnostics::startup_step("shelf_ms");
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        let updater = crate::updater::DesktopUpdater::new(settings.accepts_beta_updates());
        Self {
            view: Box::default(),
            settings_owner: crate::platform::SHELF,
            fonts: crate::fonts::FontService::default(),
            pending_font_apply: None,
            pending_custom_font_import: None,
            shelf,
            settings,
            cloud_resume_history: Default::default(),
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            updater,
        }
    }

    pub(crate) fn open_book_in_new_window(&mut self, path: &Path) {
        self.shelf.open_book_at(path, crate::shelf::OpenTarget::NewWindow);
    }

    pub(crate) fn open_book(&mut self, path: &Path) {
        self.shelf.open_book(path);
    }

    pub(crate) fn complete_shelf_open(
        &mut self,
        message: crate::shelf::OpenTaskMessage,
        runtime: &tokio::runtime::Runtime,
    ) {
        self.remember_reader_sidebar();
        self.fonts.rescan();
        if self.shelf.complete_open(message, runtime)
            && let Some(current) = self.view.reader.take()
        {
            self.view.reading_panel_restore = Some(current.reading_panel_snapshot());
            current.prepare_for_shutdown();
            runtime.spawn_blocking(move || drop(current));
        }
    }

    /// Whether the reader's chat composer owns the keyboard, which decides
    /// where a pasted clipboard image goes.
    pub(crate) fn chat_composer_accepts_paste(&self, ctx: &egui::Context) -> bool {
        if self.view.feedback.is_open() {
            return false;
        }
        self.view.reader
            .as_ref()
            .is_some_and(|reader| reader.chat_composer_accepts_paste(ctx))
    }

    pub(crate) fn paste_chat_images(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.paste_chat_images(runtime, proxy);
        }
    }

    pub(crate) fn complete_chat_paste(&mut self, message: crate::reader::ChatPasteMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_chat_paste(message);
        }
    }

    pub(crate) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        page_texture: Option<ReaderPageTexture>,
    ) -> Option<ReaderFramePlan> {
        let ui_started = std::time::Instant::now();
        window_chrome::begin_frame(ui.ctx());
        self.reconcile_state(ui.ctx());
        self.shelf.update_open_viewport(ui);
        if self.view.key == crate::platform::SHELF { self.shelf.poll_background_tasks(); }
        let open_settings_shortcut = self.settings.applied().shortcuts.open_settings.clone();
        if !self.settings_visible()
            && !self.view.feedback.is_open()
            && ui
                .ctx()
                .input_mut(|input| open_settings_shortcut.consume(input))
        {
            self.open_settings();
        }
        let feedback_shortcut_requested = !self.settings_visible()
            && !self.view.feedback.is_open()
            && ui.ctx().input_mut(|input| {
                self.settings
                    .applied()
                    .shortcuts
                    .open_feedback
                    .consume(input)
            });
        let interaction_blocked = self.settings_visible() || self.view.feedback.is_open() || feedback_shortcut_requested;
        let plan = if self.shelf.opening_visible() {
            self.shelf.opening_ui(ui, interaction_blocked);
            if !self.shelf.opening_visible() {
                if let Some(reader) = &mut self.view.reader {
                    reader.cancel_open_and_return();
                } else {
                    self.view.back_to_shelf = true;
                }
            }
            None
        } else if let Some(reader) = self.view.reader.as_mut() {
            let reader_theme = match self.settings.applied().reader_theme {
                Some(theme) => theme,
                None => {
                    let initial = crate::preferences::ReaderTheme::from_dark(
                        crate::ui::theme() == egui::Theme::Dark,
                    );
                    let _ = self.settings.apply_reader_change(
                        crate::settings::ReaderSettingsChange::Theme(initial),
                    );
                    initial
                }
            };
            let interface_dark = crate::ui::theme() == egui::Theme::Dark;
            let switched = reader_theme.is_dark() != interface_dark;
            if switched {
                crate::ui::set_active_dark(reader_theme.is_dark());
                crate::ui::apply_visuals(ui.ctx(), &crate::ui::palette());
            }
            let covers = self.shelf.reader_cover_cache();
            reader.prepare_sidebar_cover(ui.ctx(), covers);
            covers.trim_for_reader();
            // An already-open book may have been idle while another window changed tabs.
            reader.prepare_reading_tab(self.shelf.reader_ui.reading_tab());
            let plan = Some(reader.ui(ui, page_texture, interaction_blocked));
            // Keep the last selection even when the window closes with the popup open.
            if reader.is_text_settings_open() {
                self.shelf.reader_ui.remember_tab(reader.reading_tab());
            }
            if switched {
                crate::ui::set_active_dark(interface_dark);
                crate::ui::apply_visuals(ui.ctx(), &crate::ui::palette());
            }
            plan
        } else {
            if self.view.key == crate::platform::SHELF {
                self.shelf.ui(ui, interaction_blocked);
            } else {
                // A cancelled opening never turns a reader into a second shelf.
                self.view.back_to_shelf = true;
            }
            None
        };

        let settings_requested = self.view.reader.as_mut().map_or_else(
            || self.shelf.take_settings_request(),
            DesktopReader::take_settings_request,
        );
        if settings_requested {
            self.open_settings();
        }
        let feedback_requested = self.view.reader.as_mut().map_or_else(
            || self.shelf.take_feedback_request(),
            |reader| reader.take_feedback_request().then(String::new),
        );
        if feedback_requested.is_some() || feedback_shortcut_requested {
            let mut context = self.view.reader.as_ref().map_or_else(
                || crate::feedback::OpenContext::shelf(ui.ctx()),
                |reader| reader.feedback_context(ui.ctx()),
            );
            if let Some(reader) = &mut self.view.reader {
                reader.prepare_feedback_request();
            }
            context.initial_description = feedback_requested.unwrap_or_default();
            self.view.feedback.open(context);
        }
        if let Some(change) = self.view
            .reader
            .as_mut()
            .and_then(DesktopReader::take_settings_change_request)
        {
            if change.changes_font_family() {
                self.pending_font_apply = None;
            }
            if let Err(error) = self.settings.apply_reader_change(change)
                && let Some(reader) = self.view.reader.as_mut()
            {
                reader.report_settings_error(error);
            }
        }
        {
            if window_chrome::geometry(ui.ctx()).header.is_none() {
                window_chrome::fallback_header(ui);
            }
            if self.view.reader.is_none() {
                window_chrome::set_controls_visibility(ui.ctx(), 1.0);
            }
            if self.settings_visible() || self.view.feedback.is_open() {
                window_chrome::block_drag(ui.ctx());
            }
        }
        crate::fonts::publish_labels(
            ui.ctx(),
            &self.fonts.statuses,
            &self.fonts.custom_fonts,
            self.settings.applied().language,
        );
        if self.settings_owner == self.view.key {
            settings_overlay(ui.ctx(), &mut self.settings, self.shelf.sync_status());
        }
        if let Err(error)=self.settings.flush_themes(ui.ctx()) {
            if let Some(reader)=self.view.reader.as_mut(){reader.report_settings_error(format!("保存阅读主题失败：{error}"))}
            else{tracing::warn!(%error,"theme save failed")}
        }
        for family in crate::fonts::take_requests(ui.ctx()) {
            self.fonts.request_family_download(&family);
        }
        if let Some(pending) = crate::fonts::take_apply_request(ui.ctx()) {
            self.pending_font_apply = Some(pending);
        }
        if let Some(target) = crate::fonts::take_custom_import_request(ui.ctx()) {
            self.pending_custom_font_import = Some(target);
        }
        self.view.feedback
            .overlay(ui.ctx(), self.settings.applied().language);
        if let Some((account,offer,until))=&self.view.cloud_resume {
            if !self.settings.applied().sync_settings.enabled
                || *account!=crate::sync::account_key(&self.settings.applied().sync_settings)
                || *until<=std::time::Instant::now()||!self.view.reader.as_ref().is_some_and(|r|r.cloud_resume_matches(offer)) {
                self.view.cloud_resume=None;
            }
        }
        if let Some((account,offer,until))=self.view.cloud_resume.clone() {
            ui.ctx().request_repaint_after(until.saturating_duration_since(std::time::Instant::now()));
            if !self.settings_visible()&&!self.view.feedback.is_open() {
                self.cloud_resume_history.mark_shown(
                    &account,
                    &offer,
                );
                let l=self.settings.applied().language;let mut resume=false;
                let dismissed = crate::ui::show_toast_with_actions(
                    ui.ctx(),
                    "cloud-resume",
                    l.text("发现其他设备进度", "Reading progress found on another device"),
                    crate::ui::ToastKind::Neutral,
                    egui::vec2(-18.0, 62.0),
                    true,
                    |ui| {
                        resume = crate::ui::dialog_action_button(ui, l.text("跳转", "Go to"), true)
                            .clicked();
                    },
                );
                if resume {self.view.cloud_resume_accept=Some((account,offer));}
                if resume||dismissed {self.view.cloud_resume=None;}
            }
        }else{self.font_notice(ui.ctx());}
        if ui.ctx().input_mut(|input| {
            self.settings
                .applied()
                .shortcuts
                .fullscreen
                .consume(input)
        }) {
            self.view.fullscreen_toggle_requested = true;
        }
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            if self.settings.take_update_check_request() {
                self.updater.request_check(self.settings.accepts_beta_updates());
            }
            if self.settings.take_update_request() {
                self.updater.request_update();
            }
            if self.settings_owner == self.view.key {
                self.updater.overlay(ui.ctx(), self.settings.applied().language);
            }
        }
        self.apply_settings_if_changed(ui.ctx());
        if !ui.ctx().input(|input| input.pointer.any_down()) {
            self.remember_reader_sidebar();
        }
        if ui_started.elapsed() >= std::time::Duration::from_millis(100) {
            crate::diagnostics::log(
                "ui.slow_frame",
                &[
                    crate::diagnostics::Field::U64(
                        "elapsed_ms",
                        ui_started.elapsed().as_millis() as u64,
                    ),
                    crate::diagnostics::Field::Bool("reader_open", self.view.reader.is_some()),
                ],
            );
        }
        window_chrome::paint_controls(ui.ctx());
        self.sample_memory(ui.ctx());
        plan
    }

    fn sample_memory(&mut self, ctx: &egui::Context) {
        use crate::diagnostics::{Field, log};
        let reader_open = self.view.reader.is_some();
        let changed = self.view
            .memory_sample
            .is_none_or(|(_, previous)| previous != reader_open);
        if !changed
            && self.view
                .memory_sample
                .is_some_and(|(at, _)| at.elapsed().as_secs() < 10)
        {
            return;
        }
        self.view.memory_sample = Some((std::time::Instant::now(), reader_open));
        ctx.request_repaint_after(std::time::Duration::from_secs(10));
        let (reader, scenes) = self.view
            .reader
            .as_ref()
            .map(DesktopReader::memory_stats)
            .unwrap_or_default();
        let rasters = rebook_layout::raster_cache_stats();
        let covers = self.shelf.cover_cache_bytes();
        let (working_set, private_bytes) = crate::diagnostics::process_memory();
        #[cfg(all(target_os = "windows", feature = "memory-profiling"))]
        {
            let (live, peak) = rebook_windows_window_background::rust_allocation_bytes();
            log(
                "memory.rust",
                &[
                    Field::Usize("live_bytes", live),
                    Field::Usize("peak_bytes", peak),
                ],
            );
        }
        self.view.memory_peak = self.view.memory_peak.max(working_set);
        let font_memory = rebook_layout::font_backing_stats();
        log(
            "memory.caches",
            &[
                Field::Bool("reader", reader_open),
                Field::Usize("cached_catalog_fonts", self.fonts.catalog_count()),
                Field::Usize("imported_fonts", self.fonts.custom_fonts.len()),
                Field::Usize("active_reader_fonts", self.view.reader.as_ref().map_or(0, DesktopReader::active_font_count)),
                Field::Usize("live_reader_fonts", font_memory.reader_count),
                Field::Usize("reader_font_bytes", font_memory.reader_bytes),
                Field::Usize("ui_font_bytes", font_memory.ui_bytes),
                Field::Usize("pdf_font_bytes", font_memory.pdf_bytes),
                Field::Usize("cover_bytes", covers),
                Field::Usize("raster_cache_bytes", rasters.bytes),
                Field::Usize("raster_images", rasters.images),
                Field::U64("raster_hits", rasters.hits),
                Field::U64("raster_misses", rasters.misses),
                Field::Usize("layout_estimated_bytes", reader.layout_bytes),
                Field::Usize("layout_raster_bytes", reader.raster_bytes),
                Field::Usize("pinned_bytes", reader.pinned_bytes),
                Field::Usize("segments", reader.segments),
                Field::Usize("scene_cache_bytes", scenes),
                Field::Usize("working_set_bytes", working_set),
                Field::Usize("private_bytes", private_bytes),
                Field::Bool("process_counters_available", working_set > 0),
                Field::Usize("sampled_peak_working_set", self.view.memory_peak),
            ],
        );
    }

    pub(crate) fn take_fullscreen_toggle_request(&mut self) -> bool {
        std::mem::take(&mut self.view.fullscreen_toggle_requested)
    }

    pub(crate) fn open_settings_shortcut(&self) -> egui::KeyboardShortcut {
        self.settings
            .applied()
            .shortcuts
            .open_settings
            .primary()
            .unwrap_or_else(|| {
                crate::preferences::ShortcutPreferences::default()
                    .open_settings
                    .primary()
                    .unwrap()
            })
    }

    pub(crate) fn open_settings(&mut self) {
        if self.view.feedback.is_open() { return; }
        if self.settings_visible() { return; }
        self.settings_owner = self.view.key;
        if !self.settings.is_open() { self.settings.open(); }
    }

    pub(crate) fn reader_expected(&self) -> bool {
        self.shelf.opening_visible() || self.view.reader.is_some()
    }

    pub(crate) fn opening_visible(&self) -> bool {
        self.shelf.opening_visible()
    }
    pub(crate) fn opening_drawn(&self) -> bool {
        self.shelf.opening_drawn()
    }
    pub(crate) fn complete_shelf_open_header(&mut self, message: crate::shelf::OpenHeaderMessage) {
        self.shelf.complete_open_header(message);
    }

    pub(crate) fn reader_animating(&self) -> bool {
        self.view.reader
            .as_ref()
            .is_some_and(DesktopReader::reader_animating)
    }

    #[cfg(windows)]
    pub(crate) fn cpu_reader_scene(&mut self, scale: f32) -> Option<anyrender::Scene> {
        self.view.reader.as_mut().map(|reader| reader.cpu_page_scene(scale))
    }

    pub(crate) fn reader_scene(&mut self, scale: f32) -> Option<ReaderScene> {
        self.view.reader.as_mut().map(|reader| reader.page_scene_at_scale(scale))
    }

    pub(crate) fn reader_layers(&mut self) -> Option<crate::reader::LayeredReaderScene> {
        self.view.reader.as_mut().and_then(DesktopReader::layered_scene)
    }

    pub(crate) fn record_open_presentation(&mut self, ready: bool, ctx: &egui::Context) {
        self.view.presented |= ready;
        self.shelf.record_open_presentation(ready);
        if ready && let Some(reader) = self.view.reader.as_mut() {
            reader.mark_open_presented(ctx);
        }
    }

    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) -> Option<std::time::Instant> {
        let started = std::time::Instant::now();
        let global = &proxy.global;
        if self.view.key == crate::platform::SHELF { self.fonts.spawn(runtime, global); }
        if let Some(target) = self.pending_custom_font_import.take() {
            self.fonts.spawn_custom_import(target, runtime, global);
        }
        if let Some((account,offer))=self.view.cloud_resume_accept.take()
            && self.settings.applied().sync_settings.enabled
            && account==crate::sync::account_key(&self.settings.applied().sync_settings)
            && let Some(check) = self.view.reader.as_ref().and_then(DesktopReader::cloud_resume_check) {
            let wake=proxy.clone();
            runtime.spawn_blocking(move||{
                let offer = check().and_then(|(store, _, baseline)| {
                    store.resume_offer_current(&offer, &baseline).ok().filter(|ok| *ok).map(|_| offer)
                });
                let _=wake.send_event(UserEvent::CloudResumeAccepted {account,offer});
            });
        }
        if std::mem::take(&mut self.view.cloud_resume_check) {
            if let Some(check) = self.view.reader.as_ref().and_then(DesktopReader::cloud_resume_check) {
                let account=crate::sync::account_key(&self.settings.applied().sync_settings);let wake=proxy.clone();
                runtime.spawn_blocking(move || {
                    let offer = check().and_then(|(store, book, baseline)| {
                        store.resume_offer(&book, &baseline).ok().flatten()
                    });
                    let _ = wake.send_event(UserEvent::CloudResume { account, offer });
                });
            }
        }
        // Reader windows can stay active while the shelf is hidden.
        self.shelf.reader_ui.spawn_pending(runtime);
        // A pending open waits only for local discovery, never for a download.
        // Cached fonts therefore apply on the first open after a restart.
        if self.fonts.initialized {
            if self.view.key == crate::platform::SHELF {
                self.shelf.spawn_pending_tasks(runtime, global);
            }
            self.shelf.spawn_reader_tasks(runtime, proxy);
        }
        let shelf_finished = started.elapsed();
        if self.view.key == crate::platform::SHELF { self.settings.spawn_pending_tasks(runtime, global); }
        self.view.feedback.spawn_pending_tasks(runtime, proxy);
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if self.view.key == crate::platform::SHELF { self.updater.spawn_pending_tasks(runtime, global); }
        let settings_finished = started.elapsed();
        let deadline = self.view.reader.as_mut().and_then(|reader| reader.spawn_pending_tasks(runtime, proxy));
        let finished = started.elapsed();
        if finished.as_millis() >= 100 {
            use crate::diagnostics::{Field, log};
            let ms = |duration: std::time::Duration| duration.as_secs_f32() * 1000.0;
            log(
                "app.background_dispatch_slow",
                &[
                    Field::F32("total_ms", ms(finished)),
                    Field::F32("shelf_ms", ms(shelf_finished)),
                    Field::F32("settings_ms", ms(settings_finished - shelf_finished)),
                    Field::F32("reader_ms", ms(finished - settings_finished)),
                ],
            );
        }
        deadline
    }

    pub(crate) fn complete_feedback(&mut self, message: crate::feedback::Message) {
        self.view.feedback.complete(message);
    }

    pub(crate) fn complete_fonts(&mut self, message: crate::fonts::Message, _ctx: &egui::Context) {
        let fallback_family = "LXGW WenKai GB Screen";
        let had_pdf_fallback = self.fonts.is_family_ready(fallback_family);
        if self.fonts.complete(message) {
            if !had_pdf_fallback && self.fonts.is_family_ready(fallback_family) {
                self.shelf.retry_missing_covers();
            }
            if self.settings.migrate_legacy_custom_fonts(&self.fonts.custom_fonts) {
                self.shelf.apply_global_settings(self.settings.applied());
                if let Some(reader) = self.view.reader.as_mut() {
                    reader.apply_global_settings(self.settings.applied());
                }
            }
            if let Some((family, _)) = self.pending_font_apply.as_ref()
                && self.fonts.is_family_ready(family)
                && let Some((_, change)) = self.pending_font_apply.take()
            {
                if let Some(reader) = self.view.reader.as_mut() {
                    self.view.reopen_text_settings_open = reader.is_text_settings_open();
                    reader.apply_downloaded_fonts();
                }
                let _ = self.settings.apply_reader_change(change);
            }
        }
    }

    pub(crate) fn complete_custom_fonts_imported(
        &mut self,
        message: crate::fonts::CustomImportMessage,
        _ctx: &egui::Context,
    ) {
        let language = self.settings.applied().language;
        match message.result {
            Ok(imported) if !imported.is_empty() => {
                self.pending_font_apply = None;
                let first_family = imported[0].id.clone();
                self.fonts.add_custom_fonts(imported);
                let change = match message.target {
                    crate::fonts::CustomImportTarget::Cjk => {
                        crate::settings::ReaderSettingsChange::CjkFont(first_family)
                    }
                    crate::fonts::CustomImportTarget::CjkLatin => {
                        crate::settings::ReaderSettingsChange::CjkLatinFont(Some(first_family))
                    }
                    crate::fonts::CustomImportTarget::Latin => {
                        crate::settings::ReaderSettingsChange::LatinFont(first_family)
                    }
                    crate::fonts::CustomImportTarget::LatinCjk => {
                        crate::settings::ReaderSettingsChange::LatinCjkFont(Some(first_family))
                    }
                    crate::fonts::CustomImportTarget::Monospace => {
                        crate::settings::ReaderSettingsChange::MonospaceFont(first_family)
                    }
                };
                if let Some(reader) = self.view.reader.as_mut() {
                    self.view.reopen_text_settings_open = reader.is_text_settings_open();
                    reader.apply_downloaded_fonts();
                }
                let _ = self.settings.apply_reader_change(change);
            }
            Ok(_) => {}
            Err(_) => {
                if let Some(reader) = self.view.reader.as_mut() {
                    reader.show_notice(
                        language
                            .text("导入字体失败，请检查字体文件", "Failed to import font file")
                            .to_owned(),
                    );
                }
            }
        }
    }

    pub(crate) fn complete_shelf_sync_check(
        &mut self,
        message: crate::shelf::SyncCheckMessage,
    ) -> bool {
        self.shelf.complete_sync_check(message)
    }

    pub(crate) fn complete_shelf_sync(&mut self, message: SyncTaskMessage) {
        let succeeded = message.result.is_ok();
        self.shelf.complete_sync(message);
        self.view.cloud_resume_check=true;
        if succeeded && let Some(reader) = self.view.reader.as_mut() {
            reader.refresh_synced_pdf_ocr();
        }
    }

    pub(crate) fn update_shelf_sync_progress(&mut self, message: SyncProgressMessage) {
        if message.stage == crate::sync::SyncStage::ReadingApplied {
            self.view.cloud_resume_check = true;
        }
        self.shelf.update_sync_progress(message);
    }

    pub(crate) fn complete_shelf_import(&mut self, message: ShelfImportTaskMessage) {
        self.shelf.complete_import(message);
    }

    pub(crate) fn complete_settings_credentials(&mut self, message: crate::settings::CredentialsMessage) {
        self.settings.complete_credentials(message);
    }

    pub(crate) fn complete_settings_provider_models(
        &mut self,
        message: crate::settings::ProviderModelsMessage,
    ) {
        self.settings.complete_provider_models(message);
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn complete_update(&mut self, message: crate::updater::UpdateTaskMessage) {
        if let Some(result) = self.updater.complete(message) {
            self.settings.complete_update_check(result);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn take_update_install_request(&mut self) -> Option<crate::updater::InstallRequest> {
        let request = self.updater.take_install_request();
        #[cfg(target_os = "windows")]
        if request.is_some()
            && let Some(reader) = self.view.reader.as_ref()
        {
            reader.prepare_for_shutdown();
        }
        request
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    pub(crate) fn report_update_install_error(
        &mut self,
        request: crate::updater::InstallRequest,
        message: String,
    ) {
        self.updater.report_install_error(request, message);
    }

    pub(crate) fn update_save_job(&mut self) -> Box<dyn FnOnce() -> Result<(), String> + Send> {
        match self.view.reader.as_mut() {
            Some(reader) => reader.update_save_job(),
            None => {
                let pending = self.shelf.pending_open_save();
                Box::new(move || {
                    if let Some(save) = pending {
                        save.save().map_err(|error| error.to_string())?;
                    }
                    crate::statistics::flush_checked()
                })
            }
        }
    }

    pub(crate) fn complete_reader_search(&mut self, message: SearchTaskMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_search(message);
        }
    }

    pub(crate) fn complete_reader_chat(&mut self, message: ChatTaskMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_chat(message);
        }
    }

    pub(crate) fn update_reader_chat_stream(&mut self, message: ChatStreamMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.update_chat_stream(message);
        }
    }

    pub(crate) fn complete_reader_translation(&mut self, message: TranslationTaskMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_translation(message);
        }
    }

    pub(crate) fn complete_reader_toc_translation(&mut self, message: TocTranslationTaskMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_toc_translation(message);
        }
    }

    pub(crate) fn complete_reader_pdf_toc(&mut self, message: PdfTocTaskMessage) {
        let update = self.view
            .reader
            .as_mut()
            .and_then(|reader| reader.complete_pdf_toc(message));
        let Some(update) = update else {
            return;
        };
        if let Err(error) =
            self.shelf
                .update_book_metadata(&update.book_id, &update.title, &update.authors)
            && let Some(reader) = self.view.reader.as_mut()
        {
            reader.report_settings_error(format!("保存书架元数据失败：{error}"));
        }
    }

    pub(crate) fn complete_reader_pdf_ocr(&mut self, message: PdfOcrTaskMessage) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_pdf_ocr(message);
        }
    }

    pub(crate) fn complete_reader_pdf_fonts(
        &mut self,
        message: crate::async_task::TaskResult<Box<rebook_reader::PreparedReaderFonts>>,
    ) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_pdf_fonts(message);
        }
    }

    pub(crate) fn release_unused_pdf_fonts(&mut self) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.release_unused_pdf_fonts();
        }
    }

    pub(crate) fn complete_reader_pdf_original(
        &mut self,
        message: crate::reader::PdfOriginalTaskMessage,
    ) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_pdf_original(message);
        }
    }

    pub(crate) fn complete_reader_pdf_native(
        &mut self,
        message: crate::reader::PdfNativeTaskMessage,
    ) {
        if let Some(reader) = self.view.reader.as_mut() {
            reader.complete_pdf_native(message);
        }
    }

    pub(crate) fn log_reader_diagnostics(&self, event: &'static str, focused: Option<bool>) {
        if let Some(reader) = self.view.reader.as_ref() {
            reader.log_diagnostic_snapshot(event, focused);
        } else {
            crate::diagnostics::log(
                event,
                &[
                    crate::diagnostics::Field::Text("screen", "shelf"),
                    crate::diagnostics::Field::Text(
                        "focus",
                        match focused {
                            Some(true) => "true",
                            Some(false) => "false",
                            None => "unknown",
                        },
                    ),
                ],
            );
        }
    }

    fn reconcile_state(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.pointer.any_down()) {
            self.remember_reader_sidebar();
        }
        let reopen = self.view.reader.as_mut().and_then(|reader| {
            reader.take_reopen_request().map(|path| {
                (
                    path,
                    reader.take_reopen_notice(),
                    reader.take_reopen_error(),
                    reader.take_font_reopen_locator(),
                    reader.progress_save(),
                )
            })
        });
        if let Some((path, notice, error, locator, progress)) = reopen {
            self.view.pending_reader_notice = notice;
            self.view.pending_reader_error = error;
            if locator.is_none() {
                self.view.reading_panel_restore = self.view.reader.as_ref().map(DesktopReader::reading_panel_snapshot);
                self.view.reader = None;
            }
            self.shelf.reopen_reader(&path, progress);
            if let Some(locator) = locator { self.shelf.restore_open_locator(locator); }
        }
        if let Some(reader) = self.view.reader.as_mut()
            && std::mem::take(&mut reader.exit_requested)
        {
            self.view.back_to_shelf = true;
        }
        self.promote_opened_reader();
        self.apply_settings_if_changed(ctx);
    }

    fn promote_opened_reader(&mut self) {
        if let Some(mut next_reader) = self.shelf.take_opened_reader() {
            let applied = self.settings.applied().clone();
            if next_reader.font_selection_changed(&applied.typography) {
                // Settings may change while the opening worker is preparing
                // the layout. Start a new generation before showing it.
                next_reader.apply_downloaded_fonts();
                if let Some(path) = next_reader.take_reopen_request() {
                    self.shelf.reopen_reader(&path, next_reader.progress_save());
                    if let Some(locator) = next_reader.take_font_reopen_locator() {
                        self.shelf.restore_open_locator(locator);
                    }
                }
                return;
            }
            if std::mem::take(&mut self.view.reopen_text_settings_open) {
                next_reader.open_text_settings();
            }
            self.view.font_notice_dismissed = None;
            if let Some(saved) = self.view.reading_panel_restore.take() {
                next_reader.restore_reading_panel(saved);
            }
            if let Some(current) = &self.view.reader {
                next_reader.restore_reading_panel(current.reading_panel_snapshot());
                current.prepare_for_shutdown();
            }
            if self.view.focused { next_reader.activate_sync_reader(); }
            next_reader.apply_global_settings(&applied);
            if let Some(error) = self.view.pending_reader_error.take() {
                self.view.pending_reader_notice = None;
                next_reader.report_settings_error(error);
            } else if let Some(notice) = self.view.pending_reader_notice.take() {
                next_reader.show_notice(notice);
            }
            self.view.reader = Some(next_reader);
            self.view.cloud_resume_check=true;
        }
    }

    fn remember_reader_sidebar(&mut self) {
        if self.shelf.opening_visible() {
            return;
        }
        if let Some(reader) = &self.view.reader {
            self.shelf
                .remember_reader_sidebar(reader.classic_sidebar_state());
        }
    }

    fn apply_settings_if_changed(&mut self, ctx: &egui::Context) {
        let revision = self.settings.revision();
        let revision_changed = revision != self.view.applied_settings_revision;
        let applied = self.settings.applied().clone();
        if revision_changed {
            self.view.cloud_resume=None;
            self.view.cloud_resume_accept=None;
            crate::ui::apply_interface_typography(
                ctx,
                &applied.interface_typography,
                &applied.typography.monospace_font,
                applied.language,
            );
            crate::ui::set_theme(ctx, applied.theme);
        }
        let resolved_theme_changed = crate::ui::sync_system_theme(ctx, applied.theme);
        if !revision_changed && !resolved_theme_changed {
            return;
        }
        crate::ui::apply_visuals(ctx, &crate::ui::palette());
        ctx.request_repaint();
        self.shelf.apply_global_settings(&applied);
        if let Some(reader) = self.view.reader.as_mut() {
            let interface_dark = crate::ui::theme() == egui::Theme::Dark;
            let reader_dark = applied
                .reader_theme
                .map_or(interface_dark, crate::preferences::ReaderTheme::is_dark);
            if reader_dark != interface_dark {
                crate::ui::set_active_dark(reader_dark);
            }
            if reader.font_selection_changed(&applied.typography) {
                self.view.reopen_text_settings_open = reader.is_text_settings_open();
                reader.apply_downloaded_fonts();
            } else {
                reader.apply_global_settings(&applied);
            }
            if reader_dark != interface_dark {
                crate::ui::set_active_dark(interface_dark);
            }
        }
        self.view.applied_settings_revision = revision;
    }

    pub(crate) fn theme(&self) -> AppTheme {
        self.settings.applied().theme
    }

    pub(crate) fn interface_typography(&self) -> &InterfaceTypography {
        &self.settings.applied().interface_typography
    }

    pub(crate) fn monospace_font(&self) -> &str {
        &self.settings.applied().typography.monospace_font
    }

    pub(crate) fn interface_language(&self) -> crate::preferences::AppLanguage {
        self.settings.applied().language
    }
}
