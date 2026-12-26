//! Original PDFs use Hayro's own fonts. Reader typography is needed only for
//! replacement text and reflow, never for selection or original page pixels.
use super::{DesktopReader, footnote_layout::FootnoteRenderer};
use crate::async_task::{TaskResult, TaskSlot};
use crate::platform::{UserEvent, WindowProxy};
use rebook_layout::{ReaderFontBlob, ReaderTypography};
use rebook_publication::WritingSystem;
use rebook_reader::PreparedReaderFonts;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const RELEASE_DELAY: Duration = Duration::from_secs(30);

pub(super) fn load_selected(
    typography: &ReaderTypography,
    script: WritingSystem,
) -> Arc<[ReaderFontBlob]> {
    crate::fonts::store::directory().map_or_else(
        |_| Arc::default(),
        |root| {
            let custom = crate::fonts::custom::scan(&root, crate::fonts::custom::Alias::Desktop);
            crate::fonts::selected_fonts(&root, typography, script, &custom)
        },
    )
}

pub(super) fn prepare(
    typography: &ReaderTypography,
    script: WritingSystem,
    load: bool,
) -> Box<PreparedReaderFonts> {
    let fonts = if load {
        load_selected(typography, script)
    } else {
        Arc::default()
    };
    Box::new(PreparedReaderFonts::new(fonts))
}

pub(super) struct PdfFonts {
    pub(super) typography: ReaderTypography,
    // A completed load with system fallbacks can legitimately yield zero blobs.
    pub(super) loaded: bool,
    pub(super) task: TaskSlot<bool>,
    pub(super) release_at: Option<Instant>,
}

impl PdfFonts {
    pub(super) fn new(typography: ReaderTypography, loaded: bool) -> Self {
        Self {
            typography,
            loaded,
            task: TaskSlot::default(),
            release_at: None,
        }
    }

    fn schedule(&mut self, needed: bool, now: Instant) -> Option<Instant> {
        if needed || !self.loaded {
            self.release_at = None;
        }
        if self.task.active().is_some_and(|load| *load != needed) {
            self.task.cancel();
        }
        if self.loaded == needed || self.task.is_pending() {
            return None;
        }
        if !needed {
            let deadline = *self.release_at.get_or_insert(now + RELEASE_DELAY);
            if deadline > now {
                return Some(deadline);
            }
        }
        self.task.begin(needed);
        None
    }
}

impl DesktopReader {
    pub(super) fn original_pdf(&self) -> bool {
        self.format == rebook_formats::BookFormat::Pdf
            && self.pdf_ocr.mode == super::PdfOcrViewMode::Original
    }

    pub(crate) fn release_unused_pdf_fonts(&mut self) {
        if self.original_pdf() && self.pdf_fonts.loaded && !self.translation.enabled {
            self.pdf_fonts.release_at = Some(Instant::now());
        }
    }

    pub(super) fn tick_pdf_fonts(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &WindowProxy,
    ) -> Option<Instant> {
        if !self.original_pdf() {
            return None;
        }
        let deadline = self
            .pdf_fonts
            .schedule(self.translation.enabled, Instant::now());
        if let Some(request) = self.pdf_fonts.task.take_pending() {
            let proxy = proxy.clone();
            let typography = self.pdf_fonts.typography.clone();
            let script = self.source.book().metadata.writing_system();
            self.pdf_fonts.task.attach_worker(runtime.spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    prepare(&typography, script, request.payload)
                })
                .await
                .map_err(|error| error.to_string());
                let _ = proxy.send_event(UserEvent::ReaderPdfFonts(TaskResult {
                    id: request.id,
                    result,
                }));
            }));
        }
        deadline
    }

    pub(crate) fn complete_pdf_fonts(&mut self, message: TaskResult<Box<PreparedReaderFonts>>) {
        let Some(load) = self.pdf_fonts.task.complete(message.id) else {
            return;
        };
        if !self.original_pdf() || self.translation.enabled != load {
            return;
        }
        let installed = match message.result {
            Ok(fonts) => self.install_pdf_fonts(*fonts, load),
            Err(error) => {
                tracing::warn!(%error, "PDF font preparation failed");
                false
            }
        };
        if !installed {
            // Avoid a retry loop if even the background worker failed. Missing
            // files normally use the system fallback in the prepared engine.
            if load {
                self.pdf_fonts.loaded = true;
            } else {
                self.pdf_fonts.release_at = Some(Instant::now() + RELEASE_DELAY);
            }
        }
        if load && self.set_translation_rendering(true) {
            self.refresh_semantic_layout();
        }
    }

    pub(super) fn install_pdf_fonts(&mut self, fonts: PreparedReaderFonts, loaded: bool) -> bool {
        if let Err(error) = self
            .reader
            .replace_pdf_fonts(fonts, self.pdf_fonts.typography.clone())
        {
            tracing::warn!(%error, "PDF font registration failed");
            return false;
        }
        // Discard pre-change asynchronous layouts, including viewport changes
        // which could otherwise bring the old font snapshot back.
        self.discard_prepared_layout();
        if self.semantic_layout.pending_viewport.is_some() {
            self.refresh_semantic_layout();
        }
        self.sync_pdf_font_snapshot(loaded);
        true
    }

    pub(super) fn sync_pdf_font_snapshot(&mut self, loaded: bool) {
        let snapshot = self.reader.font_snapshot();
        self.footnote_layout = FootnoteRenderer::with_fonts(snapshot.clone());
        self.semantic_source.set_chart_fonts(snapshot);
        self.pdf_fonts.loaded = loaded;
        self.pdf_fonts.release_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::semantic_layout::tests::fixture;

    #[test]
    fn idle_grace_is_one_shot_and_reactivation_rejects_stale_release() {
        let mut fonts = PdfFonts::new(Default::default(), true);
        let now = Instant::now();
        let expiry = now + RELEASE_DELAY;
        assert_eq!(fonts.schedule(false, now), Some(expiry));
        assert_eq!(
            fonts.schedule(false, now + Duration::from_secs(20)),
            Some(expiry)
        );
        assert_eq!(fonts.schedule(false, expiry), None);
        let pending = fonts.task.take_pending().unwrap();
        assert!(!pending.payload);
        assert_eq!(fonts.schedule(true, expiry), None);
        assert!(fonts.task.complete(pending.id).is_none());
        assert_eq!(fonts.schedule(false, expiry), Some(expiry + RELEASE_DELAY));
    }

    #[test]
    fn deferred_is_not_missing_and_cancelled_translation_cannot_attach_fonts() {
        let (mut reader, _, _) = fixture();
        reader.format = rebook_formats::BookFormat::Pdf;
        reader.pdf_ocr.mode = super::super::PdfOcrViewMode::Original;
        reader.pdf_fonts = PdfFonts::new(reader.reader.style().typography, false);
        let statuses =
            vec![crate::fonts::Status::Ready; crate::fonts::catalog::catalog().fonts.len()];
        assert!(!reader.needs_available_fonts(&statuses));
        let now = Instant::now();
        reader.pdf_fonts.schedule(true, now);
        let request = reader.pdf_fonts.task.take_pending().unwrap();
        reader.pdf_fonts.schedule(false, now);
        reader.complete_pdf_fonts(TaskResult {
            id: request.id,
            result: Ok(Box::new(PreparedReaderFonts::new(Arc::default()))),
        });
        assert!(!reader.pdf_fonts.loaded);
        assert!(!reader.translation.render_enabled);
        assert!(!reader.pdf_fonts.task.is_pending());
    }

    #[test]
    fn pressure_releases_only_unused_fonts_and_preserves_original_position() {
        let (mut reader, _, _) = fixture();
        reader.format = rebook_formats::BookFormat::Pdf;
        reader.pdf_ocr.mode = super::super::PdfOcrViewMode::Original;
        let anchor = reader.reader.current_locator();
        let mut run_change = |load| {
            reader.translation.enabled = load;
            if !load {
                reader.set_translation_rendering(false);
                reader.release_unused_pdf_fonts();
            }
            reader.pdf_fonts.schedule(load, Instant::now());
            let task = reader.pdf_fonts.task.take_pending().unwrap();
            assert_eq!(task.payload, load);
            let fonts = if load {
                crate::fonts::embedded_reader_fonts()
            } else {
                Arc::default()
            };
            reader.complete_pdf_fonts(TaskResult {
                id: task.id,
                result: Ok(Box::new(PreparedReaderFonts::new(fonts))),
            });
            assert_eq!(reader.pdf_fonts.loaded, load);
            assert_eq!(reader.translation.render_enabled, load);
            assert_eq!(reader.active_font_count(), if load { 3 } else { 0 });
            assert_eq!(reader.reader.current_locator(), anchor);
            reader.release_unused_pdf_fonts();
            assert!(reader.pdf_fonts.release_at.is_none());
        };
        // The fixture can already contain injected test fonts.
        run_change(false);
        run_change(true);
        run_change(false);
    }
}
