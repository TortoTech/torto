#[cfg(any(target_os = "windows", target_os = "macos"))]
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

pub(crate) struct DesktopApp {
    fonts: crate::fonts::FontService,
    font_notice_dismissed: Option<u64>,
    pending_font_apply: Option<(String, crate::settings::ReaderSettingsChange)>,
    pending_custom_font_import: Option<crate::fonts::CustomImportTarget>,
    reopen_text_settings_open: bool,
    shelf: ShelfFeature,
    reader: Option<DesktopReader>,
    settings: SettingsFeature,
    feedback: crate::feedback::FeedbackFeature,
    applied_settings_revision: u64,
    pending_reader_notice: Option<String>,
    pending_reader_error: Option<String>,
    cloud_resume:Option<(String,rebook_app_core::sync::ResumeOffer,std::time::Instant)>,
    cloud_resume_check:bool,
    cloud_resume_accept:Option<(String,rebook_app_core::sync::ResumeOffer)>,
    cloud_resume_history: rebook_app_core::sync::ResumeNoticeHistory,
    fullscreen_toggle_requested: bool,
    memory_sample: Option<(std::time::Instant, bool)>,
    memory_peak: usize,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    updater: crate::updater::DesktopUpdater,
}

impl DesktopApp {
    pub(crate) fn release_offscreen_covers(&mut self, ctx: &egui::Context) -> Vec<egui::TextureId> {
        self.shelf.reader_cover_cache().release_offscreen(ctx)
    }

    pub(crate) fn feedback_accepts_paste(&self) -> bool {
        self.feedback.accepts_images()
    }

    pub(crate) fn paste_feedback_images(&mut self) {
        self.feedback.paste_images();
    }

    pub(crate) fn complete_feedback_images(&mut self, message: crate::feedback::screenshots::Message) {
        self.feedback.complete_images(message);
    }
    pub(crate) fn complete_feedback_preview(&mut self, message: crate::feedback::screenshots::PreviewMessage) {
        self.feedback.complete_preview(message);
    }
    pub(crate) fn sync_lifecycle(&mut self,foreground:bool) {
        self.shelf.sync_lifecycle(foreground);
        if foreground && let Some(reader) = &mut self.reader {
            reader.resume_after_focus();
        }
    }
    pub(crate) fn begin_exit(&mut self)->(Box<dyn FnOnce()->Result<(),String>+Send>,Option<crate::shelf::SyncTask>) {
        (self.update_save_job(),self.shelf.shutdown_sync())
    }
    pub(crate) fn complete_cloud_resume(&mut self,account:String,offer:Option<rebook_app_core::sync::ResumeOffer>) {
        if !self.settings.applied().sync_settings.enabled||account!=crate::sync::account_key(&self.settings.applied().sync_settings){return;}
        if let Some(offer)=offer
            && !self.cloud_resume_history.contains(&account, &offer)
            && self.reader.as_ref().is_some_and(|reader|reader.cloud_resume_matches(&offer)) {
            self.cloud_resume=Some((account,offer,std::time::Instant::now()+std::time::Duration::from_secs(5)));
        }
    }
    pub(crate) fn accept_cloud_resume(&mut self,account:String,offer:Option<rebook_app_core::sync::ResumeOffer>) {
        if !self.settings.applied().sync_settings.enabled||account!=crate::sync::account_key(&self.settings.applied().sync_settings){return;}
        if let Some(offer)=offer&&let Some(reader)=&mut self.reader {reader.resume_cloud_progress(&offer);}
    }
    pub(crate) fn startup_error(&self) -> Option<&str> {
        self.pending_reader_error
            .as_deref()
            .or_else(|| self.shelf.startup_error())
            .or_else(|| self.reader.as_ref().and_then(DesktopReader::startup_error))
    }
    pub(crate) fn new(library: LocalLibrary, reader_fonts: Arc<[Blob<u8>]>) -> Self {
        let settings = SettingsFeature::new();
        crate::diagnostics::startup_step("settings_ms");
        let mut shelf = ShelfFeature::new(library, reader_fonts);
        shelf.apply_global_settings(settings.applied());
        crate::diagnostics::startup_step("shelf_ms");
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let updater = crate::updater::DesktopUpdater::new(settings.accepts_beta_updates());
        Self {
            fonts: crate::fonts::FontService::default(),
            font_notice_dismissed: None,
            pending_font_apply: None,
            pending_custom_font_import: None,
            reopen_text_settings_open: false,
            shelf,
            reader: None,
            settings,
            feedback: crate::feedback::FeedbackFeature::default(),
            applied_settings_revision: 0,
            pending_reader_notice: None,
            pending_reader_error: None,
            cloud_resume:None,cloud_resume_check:false,cloud_resume_accept:None,
            cloud_resume_history: Default::default(),
            fullscreen_toggle_requested: false,
            memory_sample: None,
            memory_peak: 0,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            updater,
        }
    }

    pub(crate) fn open_book(&mut self, path: &Path) {
        self.pending_font_apply = None;
        self.pending_reader_notice = None;
        self.pending_reader_error = None;
        // A cancellable open must not invalidate the still-visible reader's
        // cache generation. Both books share the bounded cache until adoption.
        if self.reader.is_none() {
            rebook_layout::clear_raster_cache();
        }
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
            && let Some(current) = self.reader.take()
        {
            current.prepare_for_shutdown();
            runtime.spawn_blocking(move || drop(current));
        }
    }

    /// Whether the reader's chat composer owns the keyboard, which decides
    /// where a pasted clipboard image goes.
    pub(crate) fn chat_composer_accepts_paste(&self, ctx: &egui::Context) -> bool {
        if self.feedback.is_open() {
            return false;
        }
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.chat_composer_accepts_paste(ctx))
    }

    pub(crate) fn paste_chat_images(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<crate::platform::UserEvent>,
    ) {
        if let Some(reader) = self.reader.as_mut() {
            reader.paste_chat_images(runtime, proxy);
        }
    }

    pub(crate) fn complete_chat_paste(&mut self, message: crate::reader::ChatPasteMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_chat_paste(message);
        }
    }

    pub(crate) fn ui(
        &mut self,
        ui: &mut egui::Ui,
        page_texture: Option<ReaderPageTexture>,
    ) -> Option<ReaderFramePlan> {
        let ui_started = std::time::Instant::now();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        window_chrome::begin_frame(ui.ctx());
        self.reconcile_state(ui.ctx());
        self.shelf.update_open_viewport(ui);
        self.shelf.poll_background_tasks();
        let open_settings_shortcut = self.settings.applied().shortcuts.open_settings.clone();
        if !self.settings.is_open()
            && !self.feedback.is_open()
            && ui
                .ctx()
                .input_mut(|input| open_settings_shortcut.consume(input))
        {
            self.settings.open();
        }
        let feedback_shortcut_requested = !self.settings.is_open()
            && !self.feedback.is_open()
            && ui.ctx().input_mut(|input| {
                self.settings
                    .applied()
                    .shortcuts
                    .open_feedback
                    .consume(input)
            });
        let interaction_blocked = self.settings.is_open() || self.feedback.is_open() || feedback_shortcut_requested;
        let plan = if self.shelf.opening_visible() {
            self.shelf.opening_ui(ui, interaction_blocked);
            if !self.shelf.opening_visible()
                && let Some(reader) = &mut self.reader
            {
                reader.cancel_open_and_return();
            }
            None
        } else if let Some(reader) = self.reader.as_mut() {
            let reader_theme = match self.settings.applied().reader_theme {
                Some(theme) => theme,
                None => {
                    let initial = crate::preferences::ReaderTheme::from_dark(
                        crate::ui::theme() == egui::Theme::Dark,
                    );
                    self.settings.apply_reader_change(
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
            let plan = Some(reader.ui(ui, page_texture, interaction_blocked));
            if switched {
                crate::ui::set_active_dark(interface_dark);
                crate::ui::apply_visuals(ui.ctx(), &crate::ui::palette());
            }
            plan
        } else {
            self.shelf.ui(ui, interaction_blocked);
            if self.shelf.opening_visible() {
                ui.ctx().request_repaint();
            }
            None
        };

        let settings_requested = self.reader.as_mut().map_or_else(
            || self.shelf.take_settings_request(),
            DesktopReader::take_settings_request,
        );
        if settings_requested {
            self.settings.open();
        }
        let feedback_requested = self.reader.as_mut().map_or_else(
            || self.shelf.take_feedback_request(),
            DesktopReader::take_feedback_request,
        );
        if feedback_requested || feedback_shortcut_requested {
            let context = self.reader.as_ref().map_or_else(
                || crate::feedback::OpenContext::shelf(ui.ctx()),
                |reader| reader.feedback_context(ui.ctx()),
            );
            if let Some(reader) = &mut self.reader {
                reader.prepare_feedback_request();
            }
            self.feedback.open(context);
        }
        if let Some(change) = self
            .reader
            .as_mut()
            .and_then(DesktopReader::take_settings_change_request)
        {
            if change.changes_font_family() {
                self.pending_font_apply = None;
            }
            if let Err(error) = self.settings.apply_reader_change(change)
                && let Some(reader) = self.reader.as_mut()
            {
                reader.report_settings_error(error);
            }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            if window_chrome::geometry(ui.ctx()).header.is_none() {
                window_chrome::fallback_header(ui);
            }
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            if self.reader.is_none() {
                window_chrome::set_controls_visibility(ui.ctx(), 1.0);
            }
            if self.settings.is_open() || self.feedback.is_open() {
                window_chrome::block_drag(ui.ctx());
            }
        }
        crate::fonts::publish_labels(
            ui.ctx(),
            &self.fonts.statuses,
            &self.fonts.custom_fonts,
            self.settings.applied().language,
        );
        settings_overlay(ui.ctx(), &mut self.settings, self.shelf.sync_status());
        if std::mem::take(&mut self.settings.font_retry_requested) {
            self.fonts.retry();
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
        self.feedback
            .overlay(ui.ctx(), self.settings.applied().language);
        if let Some((account,offer,until))=&self.cloud_resume {
            if !self.settings.applied().sync_settings.enabled
                || *account!=crate::sync::account_key(&self.settings.applied().sync_settings)
                || *until<=std::time::Instant::now()||!self.reader.as_ref().is_some_and(|r|r.cloud_resume_matches(offer)) {
                self.cloud_resume=None;
            }
        }
        if let Some((account,offer,until))=self.cloud_resume.clone() {
            ui.ctx().request_repaint_after(until.saturating_duration_since(std::time::Instant::now()));
            if !self.settings.is_open()&&!self.feedback.is_open() {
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
                if resume {self.cloud_resume_accept=Some((account,offer));}
                if resume||dismissed {self.cloud_resume=None;}
            }
        }else{self.font_notice(ui.ctx());}
        if ui.ctx().input_mut(|input| {
            self.settings
                .applied()
                .shortcuts
                .fullscreen
                .consume(input)
        }) {
            self.fullscreen_toggle_requested = true;
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            if self.settings.take_update_check_request() {
                self.updater.request_check(self.settings.accepts_beta_updates());
            }
            if self.settings.take_update_request() {
                self.updater.request_update();
            }
            self.updater
                .overlay(ui.ctx(), self.settings.applied().language);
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
                    crate::diagnostics::Field::Bool("reader_open", self.reader.is_some()),
                ],
            );
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        window_chrome::paint_controls(ui.ctx());
        self.sample_memory(ui.ctx());
        plan
    }

    fn sample_memory(&mut self, ctx: &egui::Context) {
        use crate::diagnostics::{Field, log};
        let reader_open = self.reader.is_some();
        let changed = self
            .memory_sample
            .is_none_or(|(_, previous)| previous != reader_open);
        if !changed
            && self
                .memory_sample
                .is_some_and(|(at, _)| at.elapsed().as_secs() < 10)
        {
            return;
        }
        self.memory_sample = Some((std::time::Instant::now(), reader_open));
        ctx.request_repaint_after(std::time::Duration::from_secs(10));
        let (reader, scenes) = self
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
        self.memory_peak = self.memory_peak.max(working_set);
        let font_memory = rebook_layout::font_backing_stats();
        log(
            "memory.caches",
            &[
                Field::Bool("reader", reader_open),
                Field::Usize("cached_catalog_fonts", self.fonts.catalog_count()),
                Field::Usize("imported_fonts", self.fonts.custom_fonts.len()),
                Field::Usize("active_reader_fonts", self.reader.as_ref().map_or(0, DesktopReader::active_font_count)),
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
                Field::Usize("sampled_peak_working_set", self.memory_peak),
            ],
        );
    }

    pub(crate) fn take_fullscreen_toggle_request(&mut self) -> bool {
        std::mem::take(&mut self.fullscreen_toggle_requested)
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
        if !self.settings.is_open() && !self.feedback.is_open() {
            self.settings.open();
        }
    }

    pub(crate) fn reader_expected(&self) -> bool {
        self.shelf.opening_visible() || self.reader.is_some()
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
        self.reader
            .as_ref()
            .is_some_and(DesktopReader::reader_animating)
    }

    pub(crate) fn reader_scene(&mut self) -> Option<ReaderScene> {
        self.reader.as_mut().map(DesktopReader::page_scene)
    }

    pub(crate) fn reader_layers(&mut self) -> Option<crate::reader::LayeredReaderScene> {
        self.reader.as_mut().and_then(DesktopReader::layered_scene)
    }

    pub(crate) fn record_open_presentation(&mut self, ready: bool, ctx: &egui::Context) {
        self.shelf.record_open_presentation(ready);
        if ready && let Some(reader) = self.reader.as_mut() {
            reader.mark_open_presented(ctx);
        }
    }

    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &winit::event_loop::EventLoopProxy<UserEvent>,
    ) -> Option<std::time::Instant> {
        let started = std::time::Instant::now();
        self.fonts.spawn(runtime, proxy);
        if let Some(target) = self.pending_custom_font_import.take() {
            self.fonts.spawn_custom_import(target, runtime, proxy);
        }
        if let Some((account,offer))=self.cloud_resume_accept.take()
            && self.settings.applied().sync_settings.enabled
            && account==crate::sync::account_key(&self.settings.applied().sync_settings)
            && let Some((store,_,baseline))=self.reader.as_ref().and_then(DesktopReader::cloud_resume_check) {
            let wake=proxy.clone();
            runtime.spawn_blocking(move||{
                let offer=store.resume_offer_current(&offer,&baseline).ok().filter(|ok|*ok).map(|_|offer);
                let _=wake.send_event(UserEvent::CloudResumeAccepted {account,offer});
            });
        }
        if std::mem::take(&mut self.cloud_resume_check) {
            if let Some((store,book,baseline))=self.reader.as_ref().and_then(DesktopReader::cloud_resume_check) {
                let account=crate::sync::account_key(&self.settings.applied().sync_settings);let wake=proxy.clone();
                runtime.spawn_blocking(move||{let offer=store.resume_offer(&book,&baseline).ok().flatten();let _=wake.send_event(UserEvent::CloudResume {account,offer});});
            }
        }
        // A pending open waits only for local discovery, never for a download.
        // Cached fonts therefore apply on the first open after a restart.
        if self.fonts.initialized { self.shelf.spawn_pending_tasks(runtime, proxy); }
        let shelf_finished = started.elapsed();
        self.settings.spawn_pending_tasks(runtime, proxy);
        self.feedback.spawn_pending_tasks(runtime, proxy);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        self.updater.spawn_pending_tasks(runtime, proxy);
        let settings_finished = started.elapsed();
        let deadline = self.reader.as_mut().and_then(|reader| reader.spawn_pending_tasks(runtime, proxy));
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
        self.feedback.complete(message);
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
                if let Some(reader) = self.reader.as_mut() {
                    reader.apply_global_settings(self.settings.applied());
                }
            }
            if let Some((family, _)) = self.pending_font_apply.as_ref()
                && self.fonts.is_family_ready(family)
                && let Some((_, change)) = self.pending_font_apply.take()
            {
                if let Some(reader) = self.reader.as_mut() {
                    self.reopen_text_settings_open = reader.is_text_settings_open();
                    reader.apply_downloaded_fonts();
                }
                let _ = self.settings.apply_reader_change(change);
            }
        }
        self.settings.font_statuses = self.fonts.statuses.clone();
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
                if let Some(reader) = self.reader.as_mut() {
                    self.reopen_text_settings_open = reader.is_text_settings_open();
                    reader.apply_downloaded_fonts();
                }
                let _ = self.settings.apply_reader_change(change);
            }
            Ok(_) => {}
            Err(_) => {
                if let Some(reader) = self.reader.as_mut() {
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
        self.cloud_resume_check=true;
        if succeeded && let Some(reader) = self.reader.as_mut() {
            reader.refresh_synced_pdf_ocr();
        }
    }

    pub(crate) fn update_shelf_sync_progress(&mut self, message: SyncProgressMessage) {
        if matches!(&message.progress,crate::sync::SyncProgress::Stage {stage:crate::sync::SyncStage::ReadingApplied,..}) {self.cloud_resume_check=true;}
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

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn complete_update(&mut self, message: crate::updater::UpdateTaskMessage) {
        if let Some(result) = self.updater.complete(message) {
            self.settings.complete_update_check(result);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn take_update_install_request(&mut self) -> Option<crate::updater::InstallRequest> {
        let request = self.updater.take_install_request();
        #[cfg(target_os = "windows")]
        if request.is_some()
            && let Some(reader) = self.reader.as_ref()
        {
            reader.prepare_for_shutdown();
        }
        request
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn report_update_install_error(
        &mut self,
        request: crate::updater::InstallRequest,
        message: String,
    ) {
        self.updater.report_install_error(request, message);
    }

    pub(crate) fn update_save_job(&mut self) -> Box<dyn FnOnce() -> Result<(), String> + Send> {
        match self.reader.as_mut() {
            Some(reader) => reader.update_save_job(),
            None => Box::new(crate::statistics::flush_checked),
        }
    }

    pub(crate) fn complete_reader_search(&mut self, message: SearchTaskMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_search(message);
        }
    }

    pub(crate) fn complete_reader_chat(&mut self, message: ChatTaskMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_chat(message);
        }
    }

    pub(crate) fn update_reader_chat_stream(&mut self, message: ChatStreamMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.update_chat_stream(message);
        }
    }

    pub(crate) fn complete_reader_translation(&mut self, message: TranslationTaskMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_translation(message);
        }
    }

    pub(crate) fn complete_reader_toc_translation(&mut self, message: TocTranslationTaskMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_toc_translation(message);
        }
    }

    pub(crate) fn complete_reader_pdf_toc(&mut self, message: PdfTocTaskMessage) {
        let update = self
            .reader
            .as_mut()
            .and_then(|reader| reader.complete_pdf_toc(message));
        let Some(update) = update else {
            return;
        };
        if let Err(error) =
            self.shelf
                .update_book_metadata(&update.book_id, &update.title, &update.authors)
            && let Some(reader) = self.reader.as_mut()
        {
            reader.report_settings_error(format!("保存书架元数据失败：{error}"));
        }
    }

    pub(crate) fn complete_reader_pdf_ocr(&mut self, message: PdfOcrTaskMessage) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_pdf_ocr(message);
        }
    }

    pub(crate) fn complete_reader_pdf_original(
        &mut self,
        message: crate::reader::PdfOriginalTaskMessage,
    ) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_pdf_original(message);
        }
    }

    pub(crate) fn complete_reader_pdf_native(
        &mut self,
        message: crate::reader::PdfNativeTaskMessage,
    ) {
        if let Some(reader) = self.reader.as_mut() {
            reader.complete_pdf_native(message);
        }
    }

    pub(crate) fn log_reader_diagnostics(&self, event: &'static str, focused: Option<bool>) {
        if let Some(reader) = self.reader.as_ref() {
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
        let reopen = self.reader.as_mut().and_then(|reader| {
            reader.take_reopen_request().map(|path| {
                (
                    path,
                    reader.take_reopen_notice(),
                    reader.take_reopen_error(),
                    reader.take_font_reopen_locator(),
                )
            })
        });
        if let Some((path, notice, error, locator)) = reopen {
            self.pending_reader_notice = notice;
            self.pending_reader_error = error;
            if locator.is_none() {
                self.reader = None;
                rebook_layout::clear_raster_cache();
            }
            self.shelf.open_book(&path);
            if let Some(locator) = locator { self.shelf.restore_open_locator(locator); }
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|reader| reader.exit_requested)
        {
            if let Some(reader) = &self.reader {
                reader.prepare_for_shutdown();
            }
            self.reader = None;
            self.pending_font_apply = None;
            rebook_layout::clear_raster_cache();
            self.shelf.resume();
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
                    self.shelf.open_book(&path);
                    if let Some(locator) = next_reader.take_font_reopen_locator() {
                        self.shelf.restore_open_locator(locator);
                    }
                }
                return;
            }
            if std::mem::take(&mut self.reopen_text_settings_open) {
                next_reader.open_text_settings();
            }
            self.font_notice_dismissed = None;
            if let Some(current) = &self.reader {
                current.prepare_for_shutdown();
            }
            next_reader.activate_sync_reader();
            next_reader.apply_global_settings(&applied);
            if let Some(error) = self.pending_reader_error.take() {
                self.pending_reader_notice = None;
                next_reader.report_settings_error(error);
            } else if let Some(notice) = self.pending_reader_notice.take() {
                next_reader.show_notice(notice);
            }
            self.reader = Some(next_reader);
            self.cloud_resume_check=true;
        }
    }

    fn remember_reader_sidebar(&mut self) {
        if self.shelf.opening_visible() {
            return;
        }
        if let Some(reader) = &self.reader {
            self.shelf
                .remember_reader_sidebar(reader.classic_sidebar_state());
        }
    }

    fn apply_settings_if_changed(&mut self, ctx: &egui::Context) {
        let revision = self.settings.revision();
        let revision_changed = revision != self.applied_settings_revision;
        let applied = self.settings.applied().clone();
        if revision_changed {
            self.cloud_resume=None;
            self.cloud_resume_accept=None;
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
        if let Some(reader) = self.reader.as_mut() {
            let interface_dark = crate::ui::theme() == egui::Theme::Dark;
            let reader_dark = applied
                .reader_theme
                .map_or(interface_dark, crate::preferences::ReaderTheme::is_dark);
            if reader_dark != interface_dark {
                crate::ui::set_active_dark(reader_dark);
            }
            if reader.font_selection_changed(&applied.typography) {
                self.reopen_text_settings_open = reader.is_text_settings_open();
                reader.apply_downloaded_fonts();
            } else {
                reader.apply_global_settings(&applied);
            }
            if reader_dark != interface_dark {
                crate::ui::set_active_dark(interface_dark);
            }
        }
        self.applied_settings_revision = revision;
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
