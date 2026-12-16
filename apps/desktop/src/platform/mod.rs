mod application;
mod clipboard;
#[cfg(test)]
mod egui_alpha_tests;
#[cfg(test)]
mod native_text_input_tests;
mod egui_surface;
mod gpu;
pub(crate) mod gpu_startup;
mod reader_cleanup;
mod reader_layers;
#[cfg(test)]
pub(crate) use reader_layers::tests::LayerAudit;
mod repaint;

pub(crate) use application::run;
pub(crate) use clipboard::{
    ClipboardContent, ClipboardImage, chat_content, feedback_content, read_image_files,
};

pub(crate) enum UserEvent {
    #[cfg(target_os = "macos")]
    MemoryPressure,
    ExitReady,
    CloudResumeAccepted {account:String,offer:Option<rebook_app_core::sync::ResumeOffer>},
    CloudResume {account:String,offer:Option<rebook_app_core::sync::ResumeOffer>},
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
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    Update(crate::updater::UpdateTaskMessage),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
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
    ReaderPdfOriginal(crate::reader::PdfOriginalTaskMessage),
    ReaderPdfNative(crate::reader::PdfNativeTaskMessage),
}
