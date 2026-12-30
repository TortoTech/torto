mod application;
mod clipboard;
#[cfg(test)]
mod egui_alpha_tests;
mod egui_surface;
mod file_manager;
pub(crate) use file_manager::{FileReveal, RevealError};
#[cfg(target_os = "linux")]
pub(crate) use file_manager::open_external;
mod gpu;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{capture_activation_token, display_protocol};
pub(crate) mod gpu_startup;
#[cfg(test)]
mod native_text_input_tests;
mod reader_cleanup;
mod reader_layers;
#[cfg(test)]
pub(crate) use reader_layers::tests::LayerAudit;
mod repaint;

pub(crate) use application::run;
pub(crate) use clipboard::{
    ClipboardContent, ClipboardImage, chat_content, feedback_content, read_image_files,
};

/// Zero belongs to the shelf. Reader IDs are never recycled, even when the
/// OS reuses the same native window handle after closing and reopening a book.
pub(crate) type WindowKey = u64;
pub(crate) const SHELF: WindowKey = 0;

#[derive(Clone)]
pub(crate) struct WindowProxy {
    pub(super) key: WindowKey,
    pub(super) global: winit::event_loop::EventLoopProxy<UserEvent>,
}

impl WindowProxy {
    pub(crate) fn send_event(
        &self,
        event: UserEvent,
    ) -> Result<(), winit::event_loop::EventLoopClosed<UserEvent>> {
        if self.key == SHELF {
            self.global.send_event(event)
        } else {
            self.global
                .send_event(UserEvent::ForWindow(self.key, Box::new(event)))
        }
    }
}

pub(crate) enum UserEvent {
    ForWindow(WindowKey, Box<UserEvent>),
    ReaderSaved(WindowKey, Result<(), String>),
    #[cfg(target_os = "macos")]
    MemoryPressure,
    #[cfg(target_os = "macos")]
    Quit,
    ExitReady(Result<(), String>),
    CloudResumeAccepted {
        account: String,
        offer: Option<rebook_app_core::sync::ResumeOffer>,
    },
    CloudResume {
        account: String,
        offer: Option<rebook_app_core::sync::ResumeOffer>,
    },
    Fonts(crate::fonts::Message),
    CustomFontsImported(crate::fonts::CustomImportMessage),
    Feedback(crate::feedback::Message),
    RepaintAfter(std::time::Duration),
    EguiRepaint {
        when: std::time::Instant,
        cumulative_pass_nr: u64,
        viewport_id: egui::ViewportId,
    },
    ActivateInstance,
    OpenBook(std::path::PathBuf),
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    Update(crate::updater::UpdateTaskMessage),
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    UpdatePrepared {
        request: crate::updater::InstallRequest,
        result: Result<(), String>,
    },
    ShelfImport(crate::shelf::ShelfImportTaskMessage),
    ShelfOpen(crate::shelf::OpenTaskMessage),
    ShelfOpenHeader(crate::shelf::OpenHeaderMessage),
    ReaderRendererReady(gpu::RendererReady),
    ShelfSyncProgress(crate::shelf::SyncProgressMessage),
    ShelfSync(crate::shelf::SyncTaskMessage),
    ShelfSyncCheck(crate::shelf::SyncCheckMessage),
    SettingsCredentials(crate::settings::CredentialsMessage),
    SettingsProviderModels(crate::settings::ProviderModelsMessage),
    ReaderSearch(crate::reader::SearchTaskMessage),
    ReaderChatStream(crate::reader::ChatStreamMessage),
    ReaderChat(crate::reader::ChatTaskMessage),
    ReaderChatPaste(crate::reader::ChatPasteMessage),
    FeedbackImages(crate::feedback::screenshots::Message),
    FeedbackPreview(crate::feedback::screenshots::PreviewMessage),
    ReaderTranslation(crate::reader::TranslationTaskMessage),
    ReaderTocTranslation(crate::reader::TocTranslationTaskMessage),
    ReaderPdfToc(crate::reader::PdfTocTaskMessage),
    ReaderPdfOcr(crate::reader::PdfOcrTaskMessage),
    ReaderPdfFonts(crate::async_task::TaskResult<Box<rebook_reader::PreparedReaderFonts>>),
    ReaderPdfOriginal(crate::reader::PdfOriginalTaskMessage),
    ReaderPdfNative(crate::reader::PdfNativeTaskMessage),
}
