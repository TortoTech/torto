use rebook_app_core::reading_text::{FocusFootnoteSource, focus_block_structure_ranges, block_source_range, text_block_focus_footnotes, block_focus_footnotes, focus_footnote_text_in_section, find_block_containing_anchor, note_definition_containing_anchor, normalize_resolved_footnote_text, text_block_focus_text, block_focus_text, focus_block_paint_ranges, source_range_contains_anchor};
use crate::plugins::semantic_layout::SemanticLayoutSource;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use peniko::{Blob, Color};
use rebook_formats::{BookFormat, open_file_for_reading as open_publication_file_for_reading};
use rebook_layout::{LayoutViewport, ReaderStyle, ReaderTypesetting, SpreadMode};
use rebook_publication::{
    Block, BookSource, Inline, InlineRole, LinkRole, PublicationUrl, RenditionLayout, Rgba,
    Section, SourceAnchor, SourceRange, TableBlock, TableOfContentsOrigin, TextBlock,
    TextBlockKind,
};
use rebook_reader::{
    PageDirection, ReaderPosition, ReaderSectionPage, ReaderSelection, ReaderSelectionRect,
    ReaderSession, ReaderSnapshot, ReaderTextHit, SelectionGranularity,
};
use rebook_renderer::PageQuoteBridge;

use crate::async_task::{TaskResult, TaskSlot};
use crate::generated_toc::GeneratedTocDraft;
use crate::highlights::{HighlightStore, StoredHighlight};
use crate::library::LibraryBook;
use crate::shelf::covers::CoverSource;
use crate::plugins::{
    BlockTranslation, BookSearchResult, ChatReadingContext, ChatRequestKind, ChatResponse,
    ChatTurn, ParagraphStructureSource, PdfOcrSourceController, PdfOcrViewMode, PluginSettings,
    RewriteBookSource, TranslationBlockInput, TranslationBookSource, has_pending_pdf_ocr_task,
    load_pdf_ocr_source,
};
use crate::preferences::{
    self, AppLanguage, FocusStyle, ReaderPreferences, ReadingMode, ShortcutPreferences,
};
use crate::settings::ReaderSettingsChange;
use crate::preferences::layout::ReadingLayout;
use crate::sync::{SyncSettings, SyncStore};

const INITIAL_WIDTH: u32 = 1200;
const INITIAL_HEIGHT: u32 = 800;
const MOTION_DURATION: Duration = Duration::from_millis(180);
const TOOLBAR_MOTION_DURATION: Duration = Duration::from_millis(200);
#[cfg(test)]
const FOCUS_SCROLL_MIN_DURATION: Duration = rebook_app_core::focus_navigation::MIN_DURATION;
#[cfg(test)]
const FOCUS_SCROLL_MAX_DURATION: Duration = rebook_app_core::focus_navigation::MAX_DURATION;
const FOCUS_UNIT_MIN_HEIGHT: f32 = 240.0;
const FOCUS_TRAILING_SCROLL_SPACE: f32 = FOCUS_UNIT_MIN_HEIGHT / 2.0;
const TOOLBAR_HIDE_DELAY: Duration = Duration::from_millis(500);
const NOTICE_AUTO_DISMISS_DELAY: Duration = Duration::from_secs(3);
const MOTION_EPSILON: f32 = 0.001;
// ScrollArea rounds the content origin to physical pixels. Do not turn that
// sub-point difference into another navigation action after an animation ends.
const FOCUS_SCROLL_BOUNDARY_EPSILON: f32 = 1.0;
const SEARCH_MARK_COLOR: Color = Color::from_rgba8(250, 204, 21, 89);
const ASSISTANT_MARK_COLOR: Color = Color::from_rgba8(245, 158, 11, 56);
const FOCUS_TABLE_BOTTOM_MARGIN: f32 = 24.0;

const fn resolved_focus_cursor_hidden(default_hidden: bool, override_hidden: Option<bool>) -> bool {
    match override_hidden {
        Some(hidden) => hidden,
        None => default_hidden,
    }
}

static NEXT_SCENE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_CHAT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

mod assistant;
mod pdf_fonts;
mod pdf_zoom;
mod title_translations;
#[cfg(test)]
mod blank_lines_tests;
#[cfg(test)]
mod figure_continuation_tests;
mod chat_autocomplete;
mod chat_footnotes;
mod chat_markdown;
pub(crate) mod chrome;
pub(crate) use egui_view::paint_toolbar_title;
#[cfg(test)]
mod citation_tests;
mod completion;
mod continuous_scroll;
mod progress;
use continuous_scroll::ClassicWindow;
mod egui_view;
mod focus_lists;
mod focus_wheel;
mod footnote_layout;
mod footnote_navigation;
mod footnotes;
mod images;
mod media_preview;
mod media_links;
mod reading_panel;
pub(crate) use reading_panel::PanelRestore;
mod annotation_delete;
mod annotation_edits;
mod interaction;
mod navigation;
pub(super) mod render;
mod semantic_layout;
mod search_results;
mod settings_controller;
#[cfg(test)]
mod sidebar_navigation_tests;
mod ui_controller;

use chat_autocomplete::ChatReference;
pub(crate) use egui_view::{ReaderFramePlan, ReaderPageTexture};
pub(crate) use render::LayeredReaderScene;
pub(crate) use render::ReaderScene;
use render::{PageSceneKey, PageSceneLayers};

// Both the opening shell and the loaded book use the desktop canvas.
pub(crate) fn apply_theme_colors(style: &mut ReaderStyle, theme: egui::Theme) {
    let canvas = crate::ui::theme_palette(theme).background;
    style.background = Rgba {
        red: canvas.r(),
        green: canvas.g(),
        blue: canvas.b(),
        alpha: 255,
    };
    style.foreground = match theme {
        egui::Theme::Light => Rgba::BLACK,
        egui::Theme::Dark => Rgba {
            red: 210,
            green: 207,
            blue: 200,
            alpha: 255,
        },
    };
}

#[cfg(any(test, all(target_os = "windows", feature = "memory-profiling")))]
pub(super) fn open_reader(
    path: &Path,
    reader_fonts: Arc<[Blob<u8>]>,
    shelf_metadata: Option<BookDisplayMetadata>,
    shelf_cover: Option<PathBuf>,
    local_store: SyncStore,
) -> Result<DesktopReader, Box<dyn std::error::Error + Send + Sync>> {
    open_reader_in_viewport(
        path,
        reader_fonts,
        shelf_metadata,
        shelf_cover,
        local_store,
        default_open_viewport(),
    )
}

pub(crate) fn default_open_viewport() -> LayoutViewport {
    LayoutViewport::new(INITIAL_WIDTH, INITIAL_HEIGHT).expect("valid initial viewport")
}

fn open_cached_publication_for_reading(
    path: &Path,
    known_id: Option<&str>,
) -> Result<rebook_formats::OpenedPublication, rebook_formats::FormatError> {
    // Keep real-library measurements isolated from the user's disk cache.
    #[cfg(test)]
    if crate::diagnostics::open_capture::active() {
        return match std::env::var_os("TORTO_PERF_SOURCE_CACHE") {
            Some(directory) => rebook_formats::open_file_for_reading_cached(
                path, known_id, PathBuf::from(directory),
            ),
            None => open_publication_file_for_reading(path, known_id),
        };
    }
    match crate::smoke::project_dirs() {
        Some(project) => rebook_formats::open_file_for_reading_cached(
            path,
            known_id,
            project.cache_dir().join("reading-source-ir"),
        ),
        None => open_publication_file_for_reading(path, known_id),
    }
}

pub(crate) fn open_viewport(ui: &egui::Ui, spread: SpreadMode) -> LayoutViewport {
    let rect = ui.max_rect();
    LayoutViewport::new(
        logical_dimension(f64::from(rect.width())).max(1),
        logical_dimension(f64::from(
            rect.height() - chrome::content_top_inset(spread == SpreadMode::Scroll),
        ))
        .max(1),
    )
    .expect("nonzero opening viewport")
    .with_raster_scale(ui.ctx().pixels_per_point())
}

#[allow(
    clippy::too_many_lines,
    reason = "reader construction keeps source wrappers and persisted state restoration together"
)]
#[cfg(any(test, all(target_os = "windows", feature = "memory-profiling")))]
pub(crate) fn open_reader_in_viewport(
    path: &Path,
    reader_fonts: Arc<[Blob<u8>]>,
    shelf_metadata: Option<BookDisplayMetadata>,
    shelf_cover: Option<PathBuf>,
    local_store: SyncStore,
    viewport: LayoutViewport,
) -> Result<DesktopReader, Box<dyn std::error::Error + Send + Sync>> {
    open_reader_staged(
        path,
        reader_fonts,
        shelf_metadata,
        shelf_cover,
        local_store,
        viewport,
        None,
        None,
        |_, _, _, _, viewport| Some(viewport),
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn open_reader_staged(
    path: &Path,
    reader_fonts: Arc<[Blob<u8>]>,
    shelf_metadata: Option<BookDisplayMetadata>,
    shelf_cover: Option<PathBuf>,
    local_store: SyncStore,
    viewport: LayoutViewport,
    initial_href: Option<&rebook_publication::PublicationUrl>,
    initial_locator: Option<&rebook_publication::LocatorV1>,
    mut publish_toc: impl FnMut(
        Arc<[rebook_publication::TocEntry]>,
        ReadingMode,
        Option<String>,
        chrome::PdfToolbarState,
        LayoutViewport,
    ) -> Option<LayoutViewport>,
) -> Result<DesktopReader, Box<dyn std::error::Error + Send + Sync>> {
    let started = Instant::now();
    let publication_started = Instant::now();
    let known_publication_id = shelf_metadata.as_ref().map(|metadata| metadata.id.as_str());
    let cached_original = if BookFormat::from_file_name(
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default(),
    ) == Some(BookFormat::Pdf)
        && let Some(book_id) = known_publication_id
    {
        crate::plugins::open_cached_pdf_ocr_original(path, book_id).unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to open cached OCR descriptor; opening original PDF");
            None
        })
    } else {
        None
    };
    let mut original_cache = cached_original.clone();
    let shelf_cover = shelf_cover.map(CoverSource::File);
    let (format, canonical_source, cover) = if let Some(source) = cached_original {
        let source: Arc<dyn BookSource> = source;
        (BookFormat::Pdf, source, shelf_cover)
    } else {
        let publication = open_cached_publication_for_reading(path, known_publication_id)?;
        let cover = shelf_cover.or_else(|| {
            publication.cover_bytes().map(|bytes| CoverSource::Embedded(Arc::from(bytes)))
        });
        (publication.format(), publication.source(), cover)
    };
    let canonical_source = if format == BookFormat::Pdf && original_cache.is_none() {
        let cache = crate::plugins::cache_pdf_original_source(path, canonical_source);
        original_cache = Some(cache.clone());
        cache as Arc<dyn BookSource>
    } else {
        canonical_source
    };
    #[cfg(all(target_os = "windows", feature = "memory-profiling"))]
    crate::diagnostics::memory_checkpoint("publication_opened");
    let publication_ms = publication_started.elapsed().as_secs_f32() * 1_000.0;
    let book_id = canonical_source.book().id.to_string();
    let source_title_missing = canonical_source.book().metadata.title.trim().is_empty();
    let source_authors_missing = canonical_source
        .book()
        .metadata
        .authors
        .iter()
        .all(|author| author.trim().is_empty());
    let cached_pdf_metadata = if format == BookFormat::Pdf {
        crate::generated_metadata::load(&book_id).unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to load generated PDF metadata");
            None
        })
    } else {
        None
    };
    let mut display_metadata = resolve_book_display_metadata(
        shelf_metadata,
        &book_id,
        &canonical_source.book().metadata.title,
        &canonical_source.book().metadata.authors,
    );
    if let Some(metadata) = cached_pdf_metadata.as_ref() {
        if source_title_missing && !metadata.title.is_empty() {
            display_metadata.title.clone_from(&metadata.title);
        }
        if source_authors_missing && !metadata.authors.is_empty() {
            display_metadata.authors.clone_from(&metadata.authors);
        }
    }
    let pdf_title_missing = source_title_missing
        && cached_pdf_metadata
            .as_ref()
            .is_none_or(|metadata| metadata.title.is_empty());
    let pdf_authors_missing = source_authors_missing
        && cached_pdf_metadata
            .as_ref()
            .is_none_or(|metadata| metadata.authors.is_empty());
    let canonical_source = if format == BookFormat::Pdf {
        crate::generated_toc::load_source(Arc::clone(&canonical_source)).unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to load generated PDF table of contents");
            canonical_source
        })
    } else {
        canonical_source
    };
    let mut plugin_settings = PluginSettings::load_default().unwrap_or_else(|error| {
        tracing::warn!(%error, "failed to load plugin settings; using defaults");
        PluginSettings::default()
    });
    let source_wrappers_started = Instant::now();
    let (canonical_source, pdf_ocr_controller, pdf_ocr_available, pdf_ocr_mode) =
        if format == BookFormat::Pdf {
            match load_pdf_ocr_source(
                Arc::clone(&canonical_source),
                true, // OCR content always uses reflow; original-PDF view remains separate.
                original_cache,
            ) {
                Ok(loaded) => (
                    loaded.source,
                    loaded.controller,
                    loaded.available,
                    loaded.mode,
                ),
                Err(error) => {
                    tracing::warn!(%error, "failed to load cached PDF OCR result");
                    (canonical_source, None, false, PdfOcrViewMode::Original)
                }
            }
        } else {
            (canonical_source, None, false, PdfOcrViewMode::Original)
        };
    let source_wrappers_ms = source_wrappers_started.elapsed().as_secs_f32() * 1_000.0;
    #[cfg(all(target_os = "windows", feature = "memory-profiling"))]
    crate::diagnostics::memory_checkpoint("pdf_ocr_loaded");
    let reader_preferences = preferences::load_reader_preferences().unwrap_or_else(|error| {
        tracing::warn!(%error, "failed to load reader preferences; using defaults");
        ReaderPreferences::default()
    });
    if let Some(themes)=preferences::themes::live(){
        plugin_settings.semantic_layout.enabled=themes.draft.ai;
    }
    let fixed_canvas = canonical_source.book().is_fixed_canvas();
    let layout = ReadingLayout::resolve(
        fixed_canvas || (format == BookFormat::Pdf && pdf_ocr_mode == PdfOcrViewMode::Original),
        reader_preferences.reading_mode,
        reader_preferences.spread,
    );
    let reading_mode = layout.mode;
    let progress_store = Some(local_store.clone());
    let progress_started = Instant::now();
    let mut stored_progress = progress_store
        .as_ref()
        .map(|store| store.load_progress(&book_id))
        .transpose()?
        .flatten();
    if let Some(progress) = stored_progress.as_mut()
        && let Some(controller) = &pdf_ocr_controller
    {
        controller.remap_locator(&mut progress.locator);
    }
    let progress_ms = progress_started.elapsed().as_secs_f32() * 1_000.0;
    let opening_toc: Arc<[rebook_publication::TocEntry]> =
        canonical_source.book().table_of_contents.clone().into();
    let Some(viewport) = publish_toc(
        opening_toc.clone(),
        reading_mode,
        // A durable locator can point into a subsection of this document.
        // Publish navigation immediately, and resolve the title from the same
        // restored reader position used by the eventual visible header.
        None,
        chrome::PdfToolbarState {
            available: pdf_ocr_available,
            mode: pdf_ocr_mode,
        },
        viewport,
    ) else {
        return Err(
            std::io::Error::new(std::io::ErrorKind::Interrupted, "superseded book open").into(),
        );
    };
    let original_pdf = format == BookFormat::Pdf && pdf_ocr_mode == PdfOcrViewMode::Original;
    // Original pages and text coordinates come from Hayro. Translation (also
    // when restored at startup) requests its own fonts before drawing text.
    let reader_fonts = if reader_fonts.is_empty() && !original_pdf {
        pdf_fonts::load_selected(&reader_preferences.typography,
            canonical_source.book().metadata.writing_system())
    } else {
        reader_fonts
    };
    let fixed_page = canonical_source.book().metadata.layout == RenditionLayout::PrePaginated;
    let media_original = canonical_source.clone();
    let pipeline = rebook_app_core::reading::ReadingPipeline::new(canonical_source, &book_id, &plugin_settings, reader_fonts.clone());
    let rewrite_source = pipeline.rewrite;
    let translation_source = pipeline.translation;
    let semantic_source = pipeline.semantic;
    let cache = rebook_app_core::reading_cache::BookCache::open(&book_id)?;
    let _ = semantic_source.reading_cache.set(cache);
    let structure_source = pipeline.structure;
    let media_source = Arc::new(media_links::Source::new(structure_source.clone(), media_original));
    let source: Arc<dyn BookSource> = media_source.clone();
    let highlights_started = Instant::now();
    let mut highlight_store = HighlightStore::from_repository(local_store.clone());
    let mut highlights = highlight_store.for_book(&book_id);
    rebook_app_core::highlights::rebind_txt_highlights(source.as_ref(),&mut highlights,&local_store);
    if reader_preferences.selection_granularity == SelectionGranularity::Paragraph {
        // File-backed reflow formats have a stable content identity. PDF-derived
        // OCR/native caches can be rebuilt independently of the original file;
        // keep validating their ranges until they expose a persistent revision.
        let revision = (format != BookFormat::Pdf).then(|| {
            format!(
                "{}:{:?}",
                book_id,
                std::fs::metadata(path)
                    .ok()
                    .map(|m| (m.len(), m.modified().ok())),
            )
        });
        repair_legacy_translated_paragraph_highlights(
            rewrite_source.as_ref(),
            &mut highlights,
            &mut highlight_store,
            revision.as_deref(),
        );
    }
    // Opening preparation runs in the background. Compact only related conflict
    // copies after range repairs so identical source positions can converge too.
    match highlight_store.compact_conflicts(&book_id) {
        Ok(removed) if removed > 0 => {
            highlights = highlight_store.for_book(&book_id);
            tracing::info!(%book_id, removed, "compacted duplicate annotation conflicts");
        }
        Err(error) => tracing::warn!(%error, "failed to compact annotation conflicts"),
        _ => {}
    }
    let highlights_ms = highlights_started.elapsed().as_secs_f32() * 1_000.0;
    let mut style = ReaderStyle {
        focus_footnote_icons: !fixed_page,
        typography: reader_preferences.typography.clone(),
        ..ReaderStyle::default()
    };
    layout.apply(&mut style, &reader_preferences.typesetting);
    if format.is_markdown() {
        style.typesetting.mode = rebook_layout::TypesettingMode::Unified;
    } else if fixed_canvas || fixed_page {
        style.typesetting.mode = rebook_layout::TypesettingMode::Book;
    }
    if fixed_canvas || fixed_page {
        style.column_gap = 0.0;
    }
    apply_theme_colors(&mut style, if reader_preferences.reader_theme.is_some_and(|t|t.is_dark()){egui::Theme::Dark}else{egui::Theme::Light});
    semantic_source.configure_desktop(&crate::plugins::pdf_native::cache_identity(&book_id,rewrite_source.as_ref()),&plugin_settings,
        !fixed_page && style.typesetting.mode==rebook_layout::TypesettingMode::Unified);
    let sync_settings = SyncSettings::load_default().unwrap_or_else(|error| {
        tracing::warn!(%error, "failed to load WebDAV settings; using defaults");
        SyncSettings::new_device()
    });
    let sync_password = sync_settings.load_password().unwrap_or_else(|error| {
        tracing::warn!(%error, "failed to load WebDAV credential");
        String::new()
    });
    let explicit_locator = initial_href.map(|href| {
        let mut locator =
            rebook_publication::LocatorV1::at_start(source.book().id.clone(), href.clone());
        locator.progression = None;
        locator
    }).or_else(|| initial_locator.cloned());
    let mut restored_source_range = stored_progress
        .as_ref()
        .and_then(|progress| progress.locator.source.clone());
    let resumed = stored_progress.is_some();
    let initial_layout_started = Instant::now();
    let timing_scope = crate::diagnostics::reader_timings_enabled()
        .then(rebook_layout::timing::TimingScope::start)
        .flatten();
    let open_locator = explicit_locator
        .as_ref()
        .or_else(|| stored_progress.as_ref().map(|progress| &progress.locator));
    if explicit_locator.is_some() {
        restored_source_range = initial_locator.and_then(|locator| locator.source.clone());
    }
    let mut reader = if let Some(locator) = open_locator {
        match ReaderSession::open_deferred_with_fonts(
            Arc::clone(&source),
            viewport,
            style.clone(),
            Arc::clone(&reader_fonts),
            Some(locator),
        ) {
            Ok(reader) => reader,
            Err(error) => {
                tracing::warn!(%error, "failed to open at durable reading locator");
                restored_source_range = None;
                ReaderSession::open_deferred_with_fonts(
                    Arc::clone(&source),
                    viewport,
                    style,
                    reader_fonts,
                    None,
                )?
            }
        }
    } else {
        ReaderSession::open_deferred_with_fonts(
            Arc::clone(&source),
            viewport,
            style,
            reader_fonts,
            None,
        )?
    };
    // Focus needs the whole unit. Classic scroll extends the active segment
    // asynchronously once the actual viewport dimensions are known.
    let scroll_section = if reading_mode == ReadingMode::Focus || reader.style().spread == SpreadMode::Scroll {
        Some(Arc::new(ScrollSectionLayout::initial(
            &mut reader,
            reading_mode != ReadingMode::Focus,
            fixed_canvas || (format == BookFormat::Pdf && pdf_ocr_mode == PdfOcrViewMode::Original),
        )?))
    } else {
        None
    };
    let breakdown = timing_scope.map(rebook_layout::timing::TimingScope::finish);
    let initial_layout_ms = initial_layout_started.elapsed().as_secs_f32() * 1_000.0;
    if let Some(breakdown) = breakdown {
        use crate::diagnostics::{Field, log};
        use rebook_layout::timing::TimingStage;
        let ms = |stage| breakdown.duration(stage).as_secs_f32() * 1_000.0;
        log(
            "reader.open_breakdown",
            &[
                Field::Detail("book_id", &book_id),
                Field::F32("total_ms", breakdown.total.as_secs_f32() * 1_000.0),
                Field::F32("section_parse_ms", ms(TimingStage::SectionParse)),
                Field::F32("fonts_ms", ms(TimingStage::Fonts)),
                Field::F32("image_source_ms", ms(TimingStage::ImageSource)),
                Field::F32("image_metadata_ms", ms(TimingStage::ImageMetadata)),
                Field::F32("image_cache_ms", ms(TimingStage::ImageCache)),
                Field::F32("image_decode_ms", ms(TimingStage::ImageDecode)),
                Field::F32("image_pixels_ms", ms(TimingStage::ImagePixels)),
                Field::F32("layout_ms", ms(TimingStage::Layout)),
                Field::F32("formula_layout_ms", ms(TimingStage::FormulaLayout)),
                Field::F32("formula_raster_ms", ms(TimingStage::FormulaRaster)),
                Field::F32("glyph_shape_ms", ms(TimingStage::GlyphShape)),
                Field::F32("hyphenation_ms", ms(TimingStage::Hyphenation)),
                Field::F32("line_break_ms", ms(TimingStage::LineBreak)),
                Field::F32("pagination_ms", ms(TimingStage::Pagination)),
                Field::F32("display_list_ms", ms(TimingStage::DisplayList)),
                Field::F32("other_ms", ms(TimingStage::Other)),
                Field::Usize(
                    "sections_parsed",
                    breakdown.calls(TimingStage::SectionParse),
                ),
                Field::Usize("images_loaded", breakdown.calls(TimingStage::ImageSource)),
                Field::Usize("images_decoded", breakdown.calls(TimingStage::ImageDecode)),
            ],
        );
    }
    #[cfg(all(target_os = "windows", feature = "memory-profiling"))]
    crate::diagnostics::memory_checkpoint("initial_layout_complete");
    let initial_location = reader.location();
    crate::diagnostics::log(
        "reader.open",
        &[
            crate::diagnostics::Field::Text("format", format.label()),
            crate::diagnostics::Field::F32("publication_ms", publication_ms),
            crate::diagnostics::Field::F32("source_wrappers_ms", source_wrappers_ms),
            crate::diagnostics::Field::F32("progress_ms", progress_ms),
            crate::diagnostics::Field::F32("highlights_ms", highlights_ms),
            crate::diagnostics::Field::Bool("resumed", resumed),
            crate::diagnostics::Field::U64("viewport_width", u64::from(viewport.width)),
            crate::diagnostics::Field::U64("viewport_height", u64::from(viewport.height)),
            crate::diagnostics::Field::F32("raster_scale", viewport.raster_scale),
            crate::diagnostics::Field::F32("initial_layout_ms", initial_layout_ms),
            crate::diagnostics::Field::Usize("section", initial_location.section_index),
            crate::diagnostics::Field::Usize("segment", initial_location.segment_index),
            crate::diagnostics::Field::Usize("page", initial_location.page_index),
            crate::diagnostics::Field::Usize("page_count", initial_location.page_count),
            crate::diagnostics::Field::F32("total_ms", started.elapsed().as_secs_f32() * 1_000.0),
        ],
    );
    tracing::debug!(
        elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
        "opened book"
    );
    let mut desktop = DesktopReader::new(
        reader,
        DesktopReaderResources {
            source,
            media_source: Some(media_source),
            rewrite_source,
            translation_source,
            structure_source,
            semantic_source,
            pdf_ocr_controller,
            pdf_ocr_available,
            pdf_ocr_mode,
            cover,
            format,
            book_id,
            display_metadata,
            pdf_metadata_missing: PdfMetadataMissing {
                title: pdf_title_missing,
                authors: pdf_authors_missing,
            },
            highlight_store,
            highlights,
            progress_store,
            restored_source_range,
            plugin_settings,
            language: reader_preferences.language,
            reading_mode,

            configured_typesetting: reader_preferences.typesetting,
            focus_style: reader_preferences.focus_style,
            hide_cursor_in_focus_mode: reader_preferences.hide_cursor_in_focus_mode,
            selection_granularity: reader_preferences.selection_granularity,
            shortcuts: reader_preferences.shortcuts,
            sync_settings,
            sync_password,
            source_path: path.to_path_buf(),
        },
    );
    // Keep the user's configured names even when the no-font session had
    // to repair an unregistered custom family for its temporary layout.
    desktop.pdf_fonts.typography = reader_preferences.typography;
    desktop.scroll_section = scroll_section;
    desktop.canvas_size = Some((viewport.width, viewport.height));
    if publish_toc(
        opening_toc,
        reading_mode,
        Some(desktop.current_chapter_title().to_owned()),
        chrome::PdfToolbarState {
            available: pdf_ocr_available,
            mode: pdf_ocr_mode,
        },
        viewport,
    )
    .is_none()
    {
        return Err(
            std::io::Error::new(std::io::ErrorKind::Interrupted, "superseded book open").into(),
        );
    }
    Ok(desktop)
}

/// Opt-in headless reproduction. Reads local progress/settings but does not
/// dispatch plugin/network tasks, save progress, or create any GPU/window.
/// Build with `--features memory-profiling`, then set `TORTO_MEMORY_PROBE_BOOK`
/// to an existing library book's absolute path and run the executable.
#[cfg(all(target_os = "windows", feature = "memory-profiling"))]
pub(crate) fn probe_memory(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use crate::diagnostics::memory_checkpoint;
    memory_checkpoint("headless_baseline");
    let library = crate::library::load_default()?;
    let book = library.books().iter().find(|book| book.path == path);
    let settings = SyncSettings::load_default()?;
    let store = SyncStore::open_default(settings.device_id)?;
    let fonts = Arc::default();
    memory_checkpoint("library_loaded");
    for cycle in 0..3 {
        println!("cycle={cycle}");
        let mut reader = open_reader(
            path,
            fonts.clone(),
            book.map(BookDisplayMetadata::from),
            book.and_then(|book| book.cover_path.clone()),
            store.clone(),
        )?;
        memory_checkpoint("desktop_reader_created");
        reader.snapshot = reader
            .reader
            .resize(LayoutViewport::new(1440, 780)?.with_raster_scale(2.0))?;
        memory_checkpoint("viewport_resized");
        drop(reader.page_scene());
        memory_checkpoint("scene_encoded_without_gpu");
        let weak = Arc::downgrade(&reader.source);
        drop(reader);
        rebook_layout::clear_raster_cache();
        memory_checkpoint("reader_dropped");
        // The detached prefetch worker needs time to observe cancellation.
        for _ in 0..100 {
            if weak.strong_count() == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("source_strong_count_after_close={}", weak.strong_count());
        // A zero strong count can be observed before recursive destructors on
        // the worker finish. Sample once more after they have run.
        std::thread::sleep(std::time::Duration::from_millis(250));
        memory_checkpoint("prefetch_shutdown");
    }
    drop((library, store, fonts));
    memory_checkpoint("headless_finished");
    Ok(())
}

fn repair_legacy_translated_paragraph_highlights(
    source: &dyn BookSource,
    highlights: &mut [StoredHighlight],
    store: &mut HighlightStore,
    source_revision: Option<&str>,
) {
    use sha2::{Digest, Sha256};
    let Some(book_id) = highlights.first().map(|h| h.book_id.as_str()) else {
        return;
    };
    let checked = if source_revision.is_some() {
        store.range_checks(book_id).unwrap_or_default()
    } else {
        HashMap::new()
    };
    let fingerprint = |highlight: &StoredHighlight| {
        let bytes = serde_json::to_vec(&(
            1,
            env!("CARGO_PKG_VERSION"),
            source_revision,
            &highlight.ranges,
            &highlight.quote,
        ))
        .expect("highlight ranges are serializable");
        format!("{:x}", Sha256::digest(bytes))
    };
    let mut completed = Vec::new();
    let mut repairs = Vec::new();
    let mut indices = Vec::new();
    let mut by_section = std::collections::BTreeMap::<usize, Vec<usize>>::new();
    for (index, highlight) in highlights.iter().enumerate() {
        if checked.get(&highlight.id) == Some(&fingerprint(highlight)) {
            continue;
        }
        let [range] = highlight.ranges.as_slice() else {
            continue;
        };
        let Some(section_index) = source
            .book()
            .sections
            .iter()
            .position(|item| item.id == range.start.spine)
        else {
            continue;
        };
        by_section.entry(section_index).or_default().push(index);
    }
    // Validate every pending annotation in a chapter against one snapshot.
    // Release it before moving on, rather than retaining another book cache.
    for (section_index, annotation_indices) in by_section {
        let Ok(section) = source.parse_section(section_index) else {
            continue;
        };
        for index in annotation_indices {
            let highlight = &highlights[index];
            let range = &highlight.ranges[0];
            if let Some(repaired) =
                legacy_translated_paragraph_range(&section.blocks, range, &highlight.quote)
            {
                indices.push(index);
                repairs.push((highlight.clone(), vec![repaired]));
            } else {
                completed.push((highlight.clone(), fingerprint(highlight)));
            }
        }
    }
    // One transaction avoids a disk flush and connection per repaired record.
    match store.repair_ranges_batch(&repairs) {
        Ok(results) => {
            for ((index, (_, ranges)), saved) in indices.into_iter().zip(repairs).zip(results) {
                if !saved {
                    continue;
                } // Concurrent edit/deletion: retry its new record next time.
                let highlight = &mut highlights[index];
                highlight.ranges = ranges;
                completed.push((highlight.clone(), fingerprint(highlight)));
            }
        }
        Err(error) => tracing::warn!(%error, "failed to repair legacy translated highlights"),
    }
    if source_revision.is_some() {
        if let Err(error) = store.save_range_checks(&completed) {
            tracing::warn!(%error, "failed to save highlight compatibility checks");
        }
    }
}

fn legacy_translated_paragraph_range(
    blocks: &[Block],
    range: &SourceRange,
    quote: &str,
) -> Option<SourceRange> {
    let matches_range = |source: &&SourceRange| {
        source.start == range.start
            && source.start.spine == source.end.spine
            && source.start.node == source.end.node
            && range.start.spine == range.end.spine
            && range.start.node == range.end.node
    };
    let (canonical_range, canonical_text) = blocks.iter().find_map(|block| match block {
        Block::Text(block) => block
            .source
            .as_ref()
            .filter(matches_range)
            .map(|source| (source, crate::plugins::text_block_text(block))),
        Block::Quote(quote) => {
            quote
                .body
                .iter()
                .chain(quote.attribution.iter())
                .find_map(|block| {
                    block
                        .source
                        .as_ref()
                        .filter(matches_range)
                        .map(|source| (source, crate::plugins::text_block_text(block)))
                })
        }
        Block::Table(table) => table.text_blocks().find_map(|cell| {
            cell.source
                .as_ref()
                .filter(matches_range)
                .map(|source| (source, crate::plugins::text_block_text(cell)))
        }),
        Block::Figure(figure) => figure.text_blocks().find_map(|caption| {
            caption
                .source
                .as_ref()
                .filter(matches_range)
                .map(|source| (source, crate::plugins::text_block_text(caption)))
        }),
        Block::Note(_)
        | Block::Image(_)
        | Block::Separator(_)
        | Block::LineBreak
        | Block::PageBreak => None,
    })?;
    let stored_length = range.end.text_offset.checked_sub(range.start.text_offset)?;
    let canonical_length = canonical_range
        .end
        .text_offset
        .checked_sub(canonical_range.start.text_offset)?;
    if stored_length == 0
        || stored_length >= canonical_length
        || usize::try_from(stored_length).ok()? != quote.chars().count()
    {
        return None;
    }
    let canonical_prefix = canonical_text
        .chars()
        .take(usize::try_from(stored_length).ok()?)
        .collect::<String>();
    (canonical_prefix != quote).then(|| canonical_range.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BookDisplayMetadata {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) authors: Vec<String>,
}

impl From<&LibraryBook> for BookDisplayMetadata {
    fn from(book: &LibraryBook) -> Self {
        Self {
            id: book.id.clone(),
            title: book.title.clone(),
            authors: book.authors.clone(),
        }
    }
}

fn resolve_book_display_metadata(
    shelf_metadata: Option<BookDisplayMetadata>,
    parsed_id: &str,
    parsed_title: &str,
    parsed_authors: &[String],
) -> BookDisplayMetadata {
    shelf_metadata.unwrap_or_else(|| BookDisplayMetadata {
        id: parsed_id.to_owned(),
        title: parsed_title.to_owned(),
        authors: parsed_authors.to_vec(),
    })
}

pub(super) struct DesktopReader {
    completion: Option<completion::CompletionPage>,
    semantic_layout: semantic_layout::SemanticLayoutState,
    footnote_layout: footnote_layout::FootnoteRenderer,
    pdf_fonts: pdf_fonts::PdfFonts,
    statistics: crate::statistics::Tracker,
    reader: ReaderSession,
    images: images::ImageLoader,
    opening_prefetch_pending: bool,
    source: Arc<dyn BookSource>,
    rewrite_source: Arc<RewriteBookSource>,
    translation_source: Arc<TranslationBookSource>,
    structure_source: Arc<ParagraphStructureSource>,
    semantic_source: Arc<SemanticLayoutSource>,
    pdf_ocr_controller: Option<Arc<PdfOcrSourceController>>,
    snapshot: ReaderSnapshot,
    cover: Option<CoverSource>,
    cover_texture: Option<egui::TextureHandle>,
    format: BookFormat,
    book_id: String,
    display_metadata: BookDisplayMetadata,
    pdf_metadata_missing: PdfMetadataMissing,
    highlight_store: HighlightStore,
    highlights: Vec<StoredHighlight>,
    annotation_edits: annotation_edits::AnnotationEdits,
    progress_store: Option<SyncStore>,
    progress_writer: progress::ProgressWriter,
    selection_anchor: Option<ReaderTextHit>,
    selection: Option<ReaderSelection>,
    selection_granularity: SelectionGranularity,
    selection_toolbar_visible: bool,
    selected_image: Option<SelectedImage>,
    image_pointer_state: ImagePointerState,
    image_preview: Option<ImagePreview>,
    media_preview: media_preview::MediaPreviewController,
    annotation_note_draft: Option<AnnotationDraft>,
    selected_highlight_id: Option<String>,
    thought_popup: Option<interaction::ThoughtPopup>,
    focused_mark: Option<FocusedMark>,
    plugin_settings: PluginSettings,
    language: AppLanguage,
    reading_mode: ReadingMode,
    panel: reading_panel::Panel,
    configured_layout: ReadingLayout,

    configured_typesetting: ReaderTypesetting,
    focus_style: FocusStyle,
    hide_cursor_in_focus_mode: bool,
    cursor_last_pos: Option<egui::Pos2>,
    cursor_last_activity: Instant,
    shortcuts: ShortcutPreferences,
    sync_settings: SyncSettings,
    sync_password: String,
    search: SearchUiState,
    chat: ChatUiState,
    book_chat: Option<ChatUiState>,
    focus_chat_sessions: HashMap<String, ChatUiState>,
    focus_chat_session_key: Option<String>,
    chat_markdown: chat_markdown::ChatMarkdownState,
    translation: TranslationUiState,
    pdf_toc: PdfTocUiState,
    pdf_ocr: PdfOcrUiState,
    pdf_zoom: pdf_zoom::State,
    ui: ReaderUiState,
    canvas_size: Option<(u32, u32)>,
    scene_id: u64,
    scene_revision: u64,
    page_scenes: HashMap<PageSceneKey, Arc<PageSceneLayers>>,
    page_scene_lru: VecDeque<PageSceneKey>,
    scroll_section: Option<Arc<ScrollSectionLayout>>,
    scroll_save_due: Option<Instant>,
    scroll_viewport: Option<ScrollViewportState>,
    scroll_target_position: Option<ReaderPosition>,
    scroll_target_source: Option<SourceRange>,
    focus_units: Vec<FocusUnit>,
    focus_units_ready: bool,
    classic_footnotes: Vec<FocusFootnote>,
    footnote_loader: footnotes::FootnoteLoader,
    citation_popup_target: Option<(SourceRange, u32)>,
    anchor_preview: Option<rebook_app_core::media::AnchorPreview>,
    active_footnote_reference: Option<(SourceRange, u32)>,
    classic_footnote_anchor_y: Option<f32>,
    classic_footnote_overlay_rect: Option<egui::Rect>,
    focus_unit_index: usize,
    // Retain overflow navigation after its first step makes a reflowed block visible.
    focus_overflow_origin: Option<(SourceRange, egui::Rect, egui::Vec2, f32)>,
    focus_selection_anchor: Option<usize>,
    focus_target_offset: Option<f32>,
    focus_reflow_anchor: Option<FocusReflowAnchor>,
    focus_history: rebook_app_core::focus_navigation::UnitHistory<FocusUnitBookmark>,
    focus_anchor: Option<SourceAnchor>,
    focus_toc_override: Option<String>,
    pending_page_turn: Option<PageDirection>,
    pending_reading_unit_turn: Option<PageDirection>,
    pending_toc_navigation: Option<PendingTocNavigation>,
    pending_reading_unit_entry: Option<PageDirection>,
    pending_focus_wheel_turn: Option<PageDirection>,
    pending_keyboard_scroll_delta: f32,
    settings_requested: bool,
    feedback_requested: bool,
    settings_change_requested: Option<ReaderSettingsChange>,
    notice: Option<String>,
    notice_timer: TransientMessageTimer,
    error: Option<String>,
    error_timer: TransientMessageTimer,
    source_path: PathBuf,
    reopen_requested: Option<PathBuf>,
    reopen_font_locator: Option<rebook_publication::LocatorV1>,
    reopen_notice: Option<String>,
    reopen_error: Option<String>,
    pub(super) exit_requested: bool,
}

#[derive(Clone)]
struct PendingTocNavigation {
    id: String,
    target: PublicationUrl,
    started: Instant,
}

use crate::ui::image_preview::ImagePreview;

struct ImagePressCandidate {
    started_at: Instant,
    origin: egui::Pos2,
    image: rebook_reader::ReaderImage,
    scroll_mode: bool,
}

enum ImagePointerState {
    Idle,
    Press(ImagePressCandidate),
    SuppressNextClick,
}

struct SelectedImage {
    origin: Option<rebook_layout::RasterOrigin>,
    formula: Option<rebook_publication::MathSource>,
    pixels: Arc<[u8]>,
    size: [usize; 2],
    position: ReaderPosition,
    bounds: egui::Rect,
    scroll_mode: bool,
}

#[derive(Clone)]
struct ScrollSectionLayout {
    classic: Option<ClassicWindow>,
    section_index: usize,
    reading_unit_index: usize,
    pages: Vec<ReaderSectionPage>,
    source_pages: HashMap<(rebook_publication::SpineItemId, String), Vec<usize>>,
    page_tops: Vec<f32>,
    page_origins: Vec<f32>,
    page_heights: Vec<f32>,
    quote_bridges: Vec<ScrollQuoteBridge>,
    content_height: f32,
}

#[derive(Clone, Copy)]
struct ScrollQuoteBridge {
    top: f32,
    bottom: f32,
    style: PageQuoteBridge,
}

#[derive(Clone)]
struct FocusUnit {
    // Preserve the original section even if a preceding heading supplies the page position.
    media_block: Option<(usize, rebook_publication::media_references::MediaKind)>,
    media_key: Option<rebook_publication::media_references::MediaKey>,
    list_group: Option<Arc<focus_lists::ListGroup>>,
    range: SourceRange,
    paint_ranges: Vec<SourceRange>,
    structure_ranges: Vec<SourceRange>,
    text: String,
    clipboard_text: String,
    position: ReaderPosition,
    rect: egui::Rect,
    is_image: bool,
    image_rect: Option<egui::Rect>,
    caption_rect: Option<egui::Rect>,
    /// Display-only geometry of consecutive titles preceding this semantic unit.
    heading_rect: Option<egui::Rect>,
    is_table: bool,
    rectangular_activation: bool,
    structured_activation: bool,
    rectangular_activation_rect: Option<egui::Rect>,
    footnotes: Vec<FocusFootnote>,
}

#[derive(Clone, PartialEq)]
struct FocusFootnote {
    stable_id: Option<egui::Id>,
    owner: Option<SourceRange>,
    number: u32,
    citation: Option<(SourceRange, u32)>,
    text: String,
}

impl FocusFootnote {
    fn reference(&self) -> Option<(SourceRange, u32)> {
        self.citation.clone().or_else(|| {
            self.owner
                .clone()
                .map(|source| (source, 0x2000_0000 | self.number))
        })
    }

    fn popup_text(&self) -> &str {
        if self.citation.is_none() {
            return &self.text;
        }
        let text = self.text.trim();
        for (open, close) in [('(', ')'), ('（', '）'), ('[', ']'), ('［', '］')] {
            if let Some(inner) = text.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
                return inner.trim();
            }
        }
        text
    }
}



fn merge_focus_list_descendant(root: &mut FocusUnit, descendant: FocusUnit) {
    root.range.end = descendant.range.end;
    root.paint_ranges.extend(descendant.paint_ranges);
    root.structure_ranges.extend(descendant.structure_ranges);
    if !descendant.text.trim().is_empty() {
        if !root.text.is_empty() {
            root.text.push('\n');
        }
        root.text.push_str(&descendant.text);
    }
    if !descendant.clipboard_text.trim().is_empty() {
        if !root.clipboard_text.is_empty() {
            root.clipboard_text.push('\n');
        }
        root.clipboard_text.push_str(&descendant.clipboard_text);
    }
    root.rect = root.rect.union(descendant.rect);
    root.footnotes.extend(descendant.footnotes);
}

fn focus_list_descendant_root(active_root: Option<(usize, u8)>, depth: u8) -> Option<usize> {
    active_root.and_then(|(root_index, root_depth)| (depth > root_depth).then_some(root_index))
}

fn focus_unit_contains_source_range(unit: &FocusUnit, range: &SourceRange) -> bool {
    unit.paint_ranges.iter().any(|paint_range| {
        paint_range.start.spine == range.start.spine
            && paint_range.start.node == range.start.node
            && paint_range.start.text_offset < range.end.text_offset
            && range.start.text_offset < paint_range.end.text_offset
    })
}



#[cfg(test)]
fn text_block_footnote_references(block: &TextBlock) -> Vec<(String, PublicationUrl)> {
    block
        .content
        .iter()
        .filter_map(|inline| {
            let Inline::Text(run) = inline else {
                return None;
            };
            (run.style.link_role == LinkRole::FootnoteReference
                || (run.style.link_role == LinkRole::Normal
                    && run.style.baseline == rebook_publication::TextBaseline::Superscript))
                .then(|| run.link.clone())
                .flatten()
                .filter(|target| target.fragment().is_some())
                .map(|target| (run.text.trim().to_owned(), target))
        })
        .filter(|(marker, _)| !marker.is_empty())
        .collect()
}



fn block_is_footnote_definition(block: &Block) -> bool {
    rebook_app_core::focus_content::is_footnote_definition(block)
}

fn focus_footnote_text(
    source: &dyn BookSource,
    target: &PublicationUrl,
    marker: &str,
    current_section_index: usize,
    current_section: &Section,
    linked_sections: &mut HashMap<usize, Section>,
) -> Option<String> {
    let section_index = source
        .book()
        .sections
        .iter()
        .position(|section| section.href.path() == target.path())?;
    if section_index == current_section_index
        && let Some(text) = focus_footnote_text_in_section(current_section, target, marker)
    {
        return Some(text);
    }
    if let std::collections::hash_map::Entry::Vacant(entry) = linked_sections.entry(section_index) {
        entry.insert(source.parse_section(section_index).ok()?);
    }
    let section = linked_sections.get(&section_index)?;
    focus_footnote_text_in_section(section, target, marker)
}



fn focus_footnote_translation_ranges_in_section(section: &Section, target: &PublicationUrl) -> Vec<SourceRange> {
    rebook_app_core::reading_text::focus_footnote_translation_ranges_in_section(section, target)
}


fn markdown_table_cell(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = normalized.trim();
    let mut escaped = String::with_capacity(normalized.len());
    for character in normalized.chars() {
        match character {
            '|' => {
                let preceding_backslashes = escaped
                    .chars()
                    .rev()
                    .take_while(|character| *character == '\\')
                    .count();
                for _ in 0..=preceding_backslashes {
                    escaped.push('\\');
                }
                escaped.push('|');
            }
            '\n' => escaped.push_str("<br>"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn table_block_markdown(table: &TableBlock) -> String {
    let mut rows = Vec::with_capacity(table.rows.len());
    let mut row_spans = Vec::<usize>::new();

    for authored_row in &table.rows {
        let mut row = Vec::<String>::new();
        let mut column = 0_usize;
        for cell in &authored_row.cells {
            let column_span = usize::from(cell.column_span.max(1));
            loop {
                let end = column.saturating_add(column_span);
                if row_spans.len() < end {
                    row_spans.resize(end, 0);
                }
                if row_spans[column..end]
                    .iter()
                    .all(|remaining| *remaining == 0)
                {
                    break;
                }
                if row.len() <= column {
                    row.resize(column + 1, String::new());
                }
                column += 1;
            }

            if row.len() < column + column_span {
                row.resize(column + column_span, String::new());
            }
            row[column] = markdown_table_cell(&text_block_focus_text(&cell.text));
            let row_span = usize::from(cell.row_span.max(1));
            for remaining in &mut row_spans[column..column + column_span] {
                *remaining = row_span;
            }
            column += column_span;
        }

        if row.len() < row_spans.len() {
            row.resize(row_spans.len(), String::new());
        }
        rows.push(row);
        for remaining in &mut row_spans {
            *remaining = remaining.saturating_sub(1);
        }
    }

    let column_count = rows.iter().map(Vec::len).max().unwrap_or(0);
    if column_count == 0 {
        return String::new();
    }
    for row in &mut rows {
        row.resize(column_count, String::new());
    }

    let mut markdown = String::new();
    let push_row = |output: &mut String, row: &[String]| {
        output.push('|');
        for cell in row {
            output.push(' ');
            output.push_str(cell);
            output.push_str(" |");
        }
        output.push('\n');
    };

    // Pipe-table Markdown requires a header row. When the source has no
    // semantic header, reuse its first row instead of inventing a visible
    // empty row that changes the copied table's shape.
    push_row(&mut markdown, &rows[0]);
    push_row(&mut markdown, &vec!["---".to_owned(); column_count]);
    for row in rows.iter().skip(1) {
        push_row(&mut markdown, row);
    }
    markdown.pop();
    table
        .before
        .iter()
        .map(text_block_focus_text)
        .chain(std::iter::once(markdown))
        .chain(table.after.iter().map(text_block_focus_text))
        .collect::<Vec<_>>()
        .join("\n\n")
}





fn merge_inferred_caption_focus_unit(image: &mut FocusUnit, caption: FocusUnit) {
    image.caption_rect = Some(
        image
            .caption_rect
            .map_or(caption.rect, |rect| rect.union(caption.rect)),
    );
    image.range.end = caption.range.end;
    image.paint_ranges.extend(caption.paint_ranges);
    image.structure_ranges.extend(caption.structure_ranges);
    image.text = caption.text;
    image.clipboard_text = caption.clipboard_text;
    image.rect = image.rect.union(caption.rect);
    image.heading_rect = match (image.heading_rect, caption.heading_rect) {
        (Some(left), Some(right)) => Some(left.union(right)),
        (Some(rect), None) | (None, Some(rect)) => Some(rect),
        (None, None) => None,
    };
    image.media_key = image.media_key.take().or(caption.media_key);
    image.is_table |= caption.is_table;
    image.rectangular_activation |= caption.rectangular_activation;
    image.structured_activation |= caption.structured_activation;
    image.rectangular_activation_rect = match (
        image.rectangular_activation_rect,
        caption.rectangular_activation_rect,
    ) {
        (Some(image), Some(caption)) => Some(image.union(caption)),
        (image @ Some(_), None) => image,
        (None, caption) => caption,
    };
    image.footnotes.extend(caption.footnotes);
}


fn focus_unit_geometry_ranges(
    is_first_unit: bool,
    leading_heading_ranges: &[SourceRange],
    paint_ranges: &[SourceRange],
) -> Vec<SourceRange> {
    if !is_first_unit || leading_heading_ranges.is_empty() {
        return paint_ranges.to_vec();
    }
    leading_heading_ranges
        .iter()
        .chain(paint_ranges)
        .cloned()
        .collect()
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "renderer page coordinates are GPU-bounded and egui geometry uses f32"
)]
fn focus_unit_geometry(
    layout: &ScrollSectionLayout,
    paint_ranges: &[SourceRange],
) -> Option<(egui::Rect, ReaderPosition)> {
    let mut bounds: Option<egui::Rect> = None;
    let mut position = None;
    for page_index in layout.geometry_pages(paint_ranges) {
        let page = &layout.pages[page_index];
        for rect in page
            .page
            .source_content_bounds(paint_ranges)
            .into_iter()
        {
            let rect = egui::Rect::from_min_max(
                egui::pos2(rect.x0 as f32, layout.content_y(page_index, rect.y0 as f32)),
                egui::pos2(rect.x1 as f32, layout.content_y(page_index, rect.y1 as f32)),
            );
            bounds = Some(bounds.map_or(rect, |current| current.union(rect)));
            position.get_or_insert(page.position);
        }
    }
    bounds.zip(position)
}

fn single_focus_image_rect(
    layout: &ScrollSectionLayout,
    ranges: &[SourceRange],
) -> Option<egui::Rect> {
    let mut images = layout.geometry_pages(ranges).into_iter().flat_map(|index| {
        let page = &layout.pages[index];
        page.page
            .image_source_rects(ranges)
            .into_iter()
            .map(move |rect| {
                egui::Rect::from_min_max(
                    egui::pos2(rect.x0 as f32, layout.content_y(index, rect.y0 as f32)),
                    egui::pos2(rect.x1 as f32, layout.content_y(index, rect.y1 as f32)),
                )
            })
    });
    let first = images.next()?;
    images.next().is_none().then_some(first)
}

const fn ordered_focus_selection_bounds(anchor: usize, focus: usize) -> (usize, usize) {
    if anchor <= focus {
        (anchor, focus)
    } else {
        (focus, anchor)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "renderer page coordinates are GPU-bounded and selection geometry uses f32"
)]
fn focus_unit_selection_endpoint_rect(
    layout: &ScrollSectionLayout,
    unit: &FocusUnit,
    take_last: bool,
) -> Option<ReaderSelectionRect> {
    let mut endpoint = None;
    for index in layout.geometry_pages(&unit.paint_ranges) {
        let page = &layout.pages[index];
        for rect in page
            .page
            .source_rects(&unit.paint_ranges)
            .into_iter()
            .chain(page.page.image_source_rects(&unit.paint_ranges))
            .chain(page.page.source_table_bounds(&unit.paint_ranges))
            .chain(page.page.source_quote_bounds(&unit.paint_ranges))
        {
            let rect = ReaderSelectionRect {
                position: page.position,
                x: rect.x0 as f32,
                y: rect.y0 as f32,
                width: rect.width() as f32,
                height: rect.height() as f32,
            };
            if !take_last {
                return Some(rect);
            }
            endpoint = Some(rect);
        }
    }
    endpoint
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "renderer page coordinates are GPU-bounded and egui geometry uses f32"
)]
fn focus_block_activation_geometry(
    layout: &ScrollSectionLayout,
    paint_ranges: &[SourceRange],
) -> Option<egui::Rect> {
    layout
        .geometry_pages(paint_ranges)
        .into_iter()
        .filter_map(|page_index| {
            let page = &layout.pages[page_index];
            let rect = page.page.source_block_bounds(paint_ranges)?;
            Some(egui::Rect::from_min_max(
                egui::pos2(rect.x0 as f32, layout.content_y(page_index, rect.y0 as f32)),
                egui::pos2(rect.x1 as f32, layout.content_y(page_index, rect.y1 as f32)),
            ))
        })
        .reduce(|bounds, next| bounds.union(next))
}

fn focus_anchor_block_index(blocks: &[Block], anchor: Option<&SourceAnchor>) -> Option<usize> {
    let anchor = anchor?;
    blocks.iter().position(|block| {
        let Some(range) = block_source_range(block) else {
            return false;
        };
        source_range_contains_anchor(range, anchor)
            || focus_block_paint_ranges(block, range)
                .iter()
                .any(|range| source_range_contains_anchor(range, anchor))
    })
}

fn resolved_focus_unit_index(
    units: &[FocusUnit],
    anchor: Option<&SourceAnchor>,
    first_unit_after_anchor: Option<usize>,
    current: ReaderPosition,
) -> usize {
    anchor
        .and_then(|anchor| {
            units.iter().position(|unit| {
                source_range_contains_anchor(&unit.range, anchor)
                    || unit
                        .paint_ranges
                        .iter()
                        .any(|range| source_range_contains_anchor(range, anchor))
            })
        })
        .or(first_unit_after_anchor)
        .or_else(|| units.iter().position(|unit| unit.position == current))
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusNavigationDestination {
    AdjacentSection,
    Unit(usize),
}

fn focus_navigation_destination(
    unit_count: usize,
    current_index: usize,
    direction: PageDirection,
) -> FocusNavigationDestination {
    if unit_count == 0 || current_index >= unit_count {
        return FocusNavigationDestination::AdjacentSection;
    }
    match direction {
        PageDirection::Previous if current_index > 0 => {
            FocusNavigationDestination::Unit(current_index - 1)
        }
        PageDirection::Next if current_index + 1 < unit_count => {
            FocusNavigationDestination::Unit(current_index + 1)
        }
        PageDirection::Previous | PageDirection::Next => {
            FocusNavigationDestination::AdjacentSection
        }
    }
}

fn snapshot_position(snapshot: &ReaderSnapshot) -> ReaderPosition {
    ReaderPosition {
        section_index: snapshot.location.section_index,
        segment_index: snapshot.location.segment_index,
        page_index: snapshot.location.page_index,
    }
}



fn focus_unit_container_center_y(rect: egui::Rect) -> f32 {
    rect.top() + rect.height().max(FOCUS_UNIT_MIN_HEIGHT) / 2.0
}

fn focus_reading_window(viewport_height: f32) -> (f32, f32) {
    let height = viewport_height.min(FOCUS_UNIT_MIN_HEIGHT).max(0.0);
    let top = (viewport_height - height).max(0.0) / 2.0;
    (top, top + height)
}

fn oversized_focus_unit_scroll_bounds(
    rect: egui::Rect,
    viewport_height: f32,
    content_padding: f32,
) -> Option<(f32, f32)> {
    if rect.height() <= viewport_height + MOTION_EPSILON {
        return None;
    }
    let (window_top, window_bottom) = focus_reading_window(viewport_height);
    let top = (rect.top() + content_padding - window_top).max(0.0);
    let bottom = (rect.bottom() + content_padding - window_bottom).max(top);
    Some((top, bottom))
}

fn focus_unit_target_offset_for_rect(rect: egui::Rect, viewport_height: f32) -> f32 {
    let padding = viewport_height * 0.5;
    if let Some((top, _)) = oversized_focus_unit_scroll_bounds(rect, viewport_height, padding) {
        top
    } else {
        (focus_unit_container_center_y(rect) + padding - viewport_height / 2.0).max(0.0)
    }
}

// A single image followed by a caption is entered at the image's real center,
// even when the complete semantic unit exceeds the viewport. Leading captions
// and multi-image figures retain their reading-order-based behavior.
fn image_caption_scroll_bounds(unit: &FocusUnit, viewport_height: f32) -> Option<(f32, f32)> {
    let image = unit.image_rect?;
    if unit.rect.height() <= viewport_height + MOTION_EPSILON
        || (image.height() > viewport_height + MOTION_EPSILON
            && unit.fitting_caption(viewport_height).is_none())
        || image.top() > unit.rect.top() + MOTION_EPSILON
        || image.bottom() >= unit.rect.bottom() - MOTION_EPSILON
    {
        return None;
    }
    let start = if image.height() <= viewport_height + MOTION_EPSILON {
        image.center().y.max(0.0)
    } else {
        focus_unit_target_offset_for_rect(unit.rect, viewport_height)
    };
    let (_, window_bottom) = focus_reading_window(viewport_height);
    let end = unit.fitting_caption(viewport_height).map_or_else(
        || (unit.rect.bottom() + viewport_height * 0.5 - window_bottom).max(start),
        |caption| caption.center().y.max(start),
    );
    Some((start, end))
}

impl FocusUnit {
    fn popup_footnotes(&self) -> &[FocusFootnote] {
        self.list_group.as_ref()
            .filter(|group| group.share_notes || !group.split)
            .map_or(&self.footnotes, |group| &group.footnotes)
    }

    fn fitting_caption(&self, height: f32) -> Option<egui::Rect> {
        let caption = self.caption_rect?;
        let image = self.image_rect?;
        (caption.height() <= height + FOCUS_SCROLL_BOUNDARY_EPSILON
            && caption.top() >= image.bottom() - FOCUS_SCROLL_BOUNDARY_EPSILON)
            .then_some(caption)
    }

    fn navigation_target(
        &self,
        current: f32,
        height: f32,
        top: f32,
        bottom: f32,
        direction: PageDirection,
    ) -> Option<f32> {
        let (window_top, window_bottom) = focus_reading_window(height);
        let step = (window_bottom - window_top).max(1.0);
        if image_caption_scroll_bounds(self, height).is_some()
            && self.fitting_caption(height).is_some()
        {
            let image = self.image_rect?;
            if image.height() <= height + MOTION_EPSILON {
                // Both fit separately: exactly two stops, with reversible navigation.
                return focus_scroll_target(
                    current,
                    top,
                    bottom,
                    (bottom - top).max(1.0),
                    direction,
                );
            }
            // A tall image must still be read to its bottom before centering the caption.
            let image_end = (image.bottom() + height * 0.5 - window_bottom).clamp(top, bottom);
            match direction {
                PageDirection::Next if current >= image_end - FOCUS_SCROLL_BOUNDARY_EPSILON => {
                    return (current < bottom - FOCUS_SCROLL_BOUNDARY_EPSILON).then_some(bottom);
                }
                PageDirection::Previous if current > image_end + FOCUS_SCROLL_BOUNDARY_EPSILON => {
                    return Some(image_end);
                }
                _ => return focus_scroll_target(current, top, image_end, step, direction),
            }
        }
        focus_scroll_target(current, top, bottom, step, direction)
    }
    fn image_progress_offset(&self, height: f32, progress: f32) -> f32 {
        image_caption_scroll_bounds(self, height).map_or_else(
            || self.target_offset(height),
            |(start, end)| start + (end - start) * progress.clamp(0.0, 1.0),
        )
    }
    fn target_offset(&self, viewport_height: f32) -> f32 {
        image_caption_scroll_bounds(self, viewport_height).map_or_else(
            || focus_unit_target_offset_for_rect(self.rect, viewport_height),
            |(start, _)| start,
        )
    }

    fn offset_after_resize(&self, previous_height: f32, height: f32, current: f32) -> f32 {
        if let Some((start, end)) = image_caption_scroll_bounds(self, height) {
            if (current - self.target_offset(previous_height)).abs() <= MOTION_EPSILON {
                return start;
            }
            return (current + (height - previous_height) * 0.5).clamp(start, end);
        }
        focus_offset_after_viewport_resize(self.rect, previous_height, height, current)
    }
}

fn focus_navigation_scroll_bounds(
    rect: egui::Rect,
    viewport_height: f32,
    padding: f32,
    offset: f32,
    retained_origin: Option<f32>,
) -> Option<(f32, f32)> {
    if let Some(bounds) = oversized_focus_unit_scroll_bounds(rect, viewport_height, padding) {
        return Some(bounds);
    }
    let screen_top = rect.top() + padding - offset;
    let screen_bottom = rect.bottom() + padding - offset;
    if retained_origin.is_none()
        && screen_top >= -FOCUS_SCROLL_BOUNDARY_EPSILON
        && screen_bottom <= viewport_height + FOCUS_SCROLL_BOUNDARY_EPSILON
    {
        return None;
    }
    let origin = retained_origin.unwrap_or(offset);
    let (window_top, window_bottom) = focus_reading_window(viewport_height);
    let top = (rect.top() + padding - window_top).min(origin).max(0.0);
    let bottom = (rect.bottom() + padding - window_bottom)
        .max(origin)
        .max(top);
    Some((top, bottom))
}

fn focus_offset_after_viewport_resize(
    rect: egui::Rect,
    previous_viewport_height: f32,
    viewport_height: f32,
    current_offset: f32,
) -> f32 {
    let padding = viewport_height * 0.5;
    let Some((top, bottom)) = oversized_focus_unit_scroll_bounds(rect, viewport_height, padding)
    else {
        return focus_unit_target_offset_for_rect(rect, viewport_height);
    };
    let padding_delta = (viewport_height - previous_viewport_height) * 0.5;
    (current_offset + padding_delta).clamp(top, bottom)
}

fn focus_viewport_height_changed(previous: egui::Vec2, current: egui::Vec2) -> bool {
    // Layout rounding must not cancel a scroll animation as if the user had
    // resized the window. Real one-pixel viewport changes still count.
    (previous.y - current.y).abs() > 0.5
}

fn focus_scroll_content_height(content_height: f32, viewport_height: f32) -> f32 {
    // Focus units shorter than `FOCUS_UNIT_MIN_HEIGHT` use a virtual container
    // whose center sits up to half that minimum height below the final content
    // edge. Keep that endpoint inside the ScrollArea's reachable range so egui
    // never clamps the viewport while our animation continues past it.
    (content_height + viewport_height + FOCUS_TRAILING_SCROLL_SPACE).max(viewport_height)
}

fn focus_unit_screen_center_y(
    rect: egui::Rect,
    scroll_offset_y: f32,
    content_padding: f32,
    page_rect: egui::Rect,
) -> f32 {
    page_rect.top() + rect.center().y + content_padding - scroll_offset_y
}

fn focus_scroll_duration(distance: f32) -> Duration {
    rebook_app_core::focus_navigation::duration(distance)
}

fn focus_scroll_target(
    current: f32,
    top: f32,
    bottom: f32,
    step: f32,
    direction: PageDirection,
) -> Option<f32> {
    rebook_app_core::focus_navigation::overflow_target(current, top, bottom, step, matches!(direction, PageDirection::Next))
}

impl ScrollSectionLayout {
    fn initial(reader: &mut ReaderSession, classic: bool, physical: bool) -> Result<Self, rebook_reader::ReaderError> {
        let pages = if classic {
            reader.current_scroll_segment()
        } else {
            reader.current_reading_unit_pages()?
        };
        Ok(Self::build(
            reader.current_reading_unit_sections().start,
            reader.reading_unit_location().index,
            pages,
            physical,
            classic.then(ClassicWindow::default),
        ))
    }

    #[cfg(test)]
    fn new(section: usize, unit: usize, pages: Vec<ReaderSectionPage>, physical: bool) -> Self {
        Self::build(section, unit, pages, physical, None)
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "logical page dimensions are GPU-bounded and egui geometry uses f32"
    )]
    fn build(
        section_index: usize,
        reading_unit_index: usize,
        pages: Vec<ReaderSectionPage>,
        preserve_physical_pages: bool,
        classic: Option<ClassicWindow>,
    ) -> Self {
        let mut source_pages: HashMap<(rebook_publication::SpineItemId, String), Vec<usize>> =
            HashMap::new();
        for (index, page) in pages.iter().enumerate() {
            for source in page.page.geometry_sources() {
                let entries = source_pages
                    .entry((source.start.spine.clone(), source.start.node.clone()))
                    .or_default();
                if entries.last() != Some(&index) {
                    entries.push(index);
                }
            }
        }
        let mut cursor = 0.0;
        let mut page_tops = Vec::with_capacity(pages.len());
        let mut page_origins = Vec::with_capacity(pages.len());
        let mut page_heights = Vec::with_capacity(pages.len());
        let mut quote_bridges = Vec::new();
        for (index, entry) in pages.iter().enumerate() {
            let logical_height = entry.page.height() as f32;
            let content_top = entry
                .visible_top
                .or_else(|| entry.page.content_top())
                .unwrap_or(0.0)
                .clamp(0.0, logical_height);
            let content_bottom = entry
                .visible_bottom
                .or_else(|| entry.page.content_bottom())
                .unwrap_or(logical_height)
                .clamp(content_top, logical_height);
            let leading_gap = if index == 0 || entry.visible_top.is_some() {
                0.0
            } else if preserve_physical_pages {
                if classic.is_some() { 10.0 } else { 0.0 }
            } else if classic.is_some()
                && entry.position.section_index != pages[index - 1].position.section_index
            {
                entry.page.leading_gap().max(14.0)
            } else {
                entry.page.leading_gap()
            };
            let page_origin = if preserve_physical_pages || entry.visible_top.is_some() || index > 0
            {
                content_top
            } else {
                0.0
            };
            let page_height = if preserve_physical_pages {
                content_bottom - content_top
            } else {
                content_bottom - page_origin
            };
            if leading_gap > 0.0 {
                if let Some(previous) = index.checked_sub(1).and_then(|index| pages.get(index))
                    && let Some(style) = previous.page.quote_bridge_to(&entry.page)
                {
                    quote_bridges.push(ScrollQuoteBridge {
                        top: cursor,
                        bottom: cursor + leading_gap,
                        style,
                    });
                }
                if let Some(previous_height) = page_heights.last_mut() {
                    *previous_height += leading_gap;
                }
                cursor += leading_gap;
            }
            page_tops.push(cursor);
            page_origins.push(page_origin);
            page_heights.push(page_height);
            cursor += page_height;
        }
        Self {
            section_index,
            reading_unit_index,
            classic,
            pages,
            source_pages,
            page_tops,
            page_origins,
            page_heights,
            quote_bridges,
            content_height: cursor,
        }
    }

    // The index only selects candidates. The existing renderer queries still
    // decide exact range intersections and retain their ordering and geometry.
    fn geometry_pages(&self, ranges: &[SourceRange]) -> Vec<usize> {
        let mut indices = Vec::new();
        for range in ranges {
            if let Some(pages) = self
                .source_pages
                .get(&(range.start.spine.clone(), range.start.node.clone()))
            {
                indices.extend(pages);
            }
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    fn page_top(&self, position: ReaderPosition) -> Option<f32> {
        self.pages
            .iter()
            .position(|entry| entry.position == position)
            .and_then(|index| self.page_tops.get(index).copied())
    }

    fn page_at_content_y(&self, y: f32) -> Option<(usize, f32)> {
        let index = self.page_tops.partition_point(|top| *top <= y).checked_sub(1)?;
        let local_y = y - self.page_tops[index];
        (local_y < self.page_heights[index]).then_some((index, local_y + self.page_origins[index]))
    }

    fn content_y(&self, index: usize, page_y: f32) -> f32 {
        self.page_tops[index] + page_y - self.page_origins[index]
    }

    fn content_y_for_position(&self, position: ReaderPosition, page_y: f32) -> Option<f32> {
        let index = self
            .pages
            .iter()
            .position(|entry| entry.position == position)?;
        Some(self.content_y(index, page_y))
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "display-list coordinates are viewport-bounded f32 values stored in kurbo f64"
    )]
    fn source_top(&self, range: &SourceRange) -> Option<f32> {
        self.pages.iter().enumerate().find_map(|(index, entry)| {
            entry
                .page
                .source_content_bounds(std::slice::from_ref(range))
                .map(|bounds| self.content_y(index, bounds.y0 as f32))
        })
    }

    fn selected_text_bounds(&self, ranges: &[SourceRange]) -> Option<(f32, f32)> {
        self.geometry_pages(ranges)
            .into_iter()
            .flat_map(|index| {
                self.pages[index].page.source_rects(ranges).into_iter().map(move |rect| {
                    (self.content_y(index, rect.y0 as f32), self.content_y(index, rect.y1 as f32))
                })
            })
            .reduce(|(top, bottom), (y0, y1)| (top.min(y0), bottom.max(y1)))
    }

    #[cfg(any(debug_assertions, test))]
    fn source_line_rects(&self, range: &SourceRange) -> Vec<egui::Rect> {
        self.pages
            .iter()
            .enumerate()
            .flat_map(|(index, entry)| {
                entry
                    .page
                    .source_rects(std::slice::from_ref(range))
                    .into_iter()
                    .map(move |rect| {
                        egui::Rect::from_min_max(
                            egui::pos2(rect.x0 as f32, self.content_y(index, rect.y0 as f32)),
                            egui::pos2(rect.x1 as f32, self.content_y(index, rect.y1 as f32)),
                        )
                    })
            })
            .collect()
    }

    fn source_baseline(&self, range: &SourceRange) -> Option<f32> {
        self.pages.iter().enumerate().find_map(|(index, entry)| {
            entry
                .page
                .source_text_baseline(range)
                .map(|y| self.content_y(index, y))
        })
    }

    fn first_visible_page(&self, offset_y: f32) -> Option<ReaderPosition> {
        self.page_at_content_y(offset_y.max(0.0))
            .map(|(index, _)| self.pages[index].position)
    }

    fn visible_pages(&self, viewport: ScrollViewportState) -> Vec<ReaderPosition> {
        let bottom = viewport.offset_y + viewport.size.y;
        self.pages
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                let top = self.page_tops[*index];
                let page_bottom = top + self.page_heights[*index];
                page_bottom > viewport.offset_y && top < bottom
            })
            .map(|(_, entry)| entry.position)
            .collect()
    }
}

#[derive(Clone, Copy)]
struct ScrollViewportState {
    offset_y: f32,
    size: egui::Vec2,
}

#[derive(Clone)]
struct FocusReflowAnchor {
    viewport: ScrollViewportState,
    section_index: usize,
    reading_unit_index: usize,
    range: SourceRange,
    screen_y: f32,
    uses_baseline: bool,
    stationary_viewport: Option<ScrollViewportState>,
    #[cfg(debug_assertions)]
    previous_lines: Vec<(SourceRange, Vec<egui::Rect>)>,
    #[cfg(debug_assertions)]
    previous_offset: f32,
    image_progress: Option<f32>,
}

#[derive(Clone)]
struct FocusUnitBookmark {
    focus: SourceAnchor,
    viewport: Option<FocusReflowAnchor>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusReflowKind {
    ParagraphStructure,
    DocumentLayout,
}

fn reflow_anchor_offset(
    content_y: f32,
    screen_y: f32,
    viewport_height: f32,
    content_height: f32,
) -> f32 {
    (content_y + viewport_height * 0.5 - screen_y).clamp(
        0.0,
        (focus_scroll_content_height(content_height, viewport_height) - viewport_height).max(0.0),
    )
}

impl DesktopReader {
    fn retain_viewport_reflow_anchor(&mut self, size: egui::Vec2, raster_scale: f32) {
        let viewport = self.reader.viewport();
        if self.semantic_layout.pending_viewport.is_none()
            && self.semantic_layout.viewport_anchor.is_none()
            && (logical_dimension(f64::from(size.x)) != viewport.width
                || logical_dimension(f64::from(size.y)) != viewport.height
                || raster_scale != viewport.raster_scale)
        {
            // Keep the presented text position while drawing the old layout
            // into the larger viewport and later adopting the new layout.
            // A completed background layout may not have been presented yet.
            // Carry its pending restore through another resize instead of
            // hit-testing an invalidated scroll layout or a different line.
            let pending = if self.is_focus_mode() { None } else { self.focus_reflow_anchor.clone() };
            self.semantic_layout.viewport_anchor = pending
                .or_else(|| self.capture_reflow_anchor(FocusReflowKind::DocumentLayout));
        }
    }

    fn capture_reflow_anchor(&self, kind: FocusReflowKind) -> Option<FocusReflowAnchor> {
        if self.is_focus_mode() {
            self.capture_focus_reflow_anchor(kind)
        } else if self.is_scroll_mode() {
            // Classic scroll reflows must also keep the visible text stationary:
            // restoring the paragraph's top would visibly slide the text down
            // whenever the viewport width changes (left sidebar, window resize).
            self.capture_classic_reflow_anchor()
        } else {
            None
        }
    }

    /// Anchors the exact text cluster at the top of the classic scroll
    /// viewport, mirroring the focus-mode document anchor.
    fn capture_classic_reflow_anchor(&self) -> Option<FocusReflowAnchor> {
        let viewport = self.scroll_viewport?;
        let layout = self.scroll_section.as_ref()?;
        let padding = self.scroll_content_padding(viewport.size.y);
        let visible_top = viewport.offset_y - padding;
        let (page_index, page_y) = layout.page_at_content_y(visible_top.max(0.0))?;
        let page = &layout.pages[page_index].page;
        #[allow(
            clippy::cast_precision_loss,
            reason = "display-list coordinates are viewport-bounded f32 values stored in kurbo f64"
        )]
        let page_width = page.width() as f32;
        let left = rebook_layout::reading_content_left(page_width, &self.reader.style());
        let hit = page.hit_test_text(left, page_y, false)?;
        let bytes = if hit.cluster_start < hit.cluster_end {
            hit.cluster_start..hit.cluster_end
        } else {
            // Inexact hit testing returns a cursor, not a selected cluster.
            // Resolve a real UTF-8 character so an empty selection cannot
            // discard the visible anchor inside a long paragraph.
            let text = page.text_region_text(hit.region_index)?;
            let visible = page.text_region_visible_range(hit.region_index)?;
            let start = hit.byte_index.clamp(visible.start, visible.end);
            if let Some(character) = text.get(start..visible.end)?.chars().next() {
                start..start + character.len_utf8()
            } else {
                let (index, _) = text.get(visible.clone())?.char_indices().next_back()?;
                visible.start + index..visible.end
            }
        };
        let fragment = page.selection_fragment(hit.region_index, bytes)?;
        let baseline = layout.source_baseline(&fragment.range);
        let anchor_y = baseline.or_else(|| layout.source_top(&fragment.range))?;
        Some(FocusReflowAnchor {
            viewport,
            section_index: layout.section_index,
            reading_unit_index: layout.reading_unit_index,
            range: fragment.range,
            screen_y: anchor_y + padding - viewport.offset_y,
            uses_baseline: baseline.is_some(),
            stationary_viewport: None,
            #[cfg(debug_assertions)]
            previous_lines: Vec::new(),
            #[cfg(debug_assertions)]
            previous_offset: viewport.offset_y,
            image_progress: None,
        })
    }

    fn viewport_preview_offset(&self, height: f32, content_height: f32) -> Option<f32> {
        let anchor = self.semantic_layout.viewport_anchor.as_ref()?;
        let viewport = anchor.viewport;
        let maximum = if self.is_focus_mode() {
            // Focus has virtual trailing space for short reading units.
            focus_scroll_content_height(content_height, height) - height
        } else {
            content_height - height
        }.max(0.0);
        Some(
            (viewport.offset_y + self.scroll_content_padding(height)
                - self.scroll_content_padding(viewport.size.y))
            .clamp(
                0.0,
                maximum,
            ),
        )
    }

    pub(crate) fn cancel_open_and_return(&mut self) {
        self.request_exit();
    }

    pub(crate) fn reader_animating(&self) -> bool {
        self.ui.is_animating()
    }

    pub(crate) fn classic_sidebar_state(&self) -> chrome::SidebarState {
        if self.reading_mode == ReadingMode::Classic {
            chrome::SidebarState {
                open: self.ui.sidebar_open,
                pinned: self.ui.sidebar_pinned,
                width: self.ui.sidebar_width,
            }
        } else {
            self.ui.classic_sidebar
        }
    }

    pub(crate) fn adopt_opening_chrome(
        &mut self,
        mode: ReadingMode,
        sidebar: chrome::SidebarState,
        classic: chrome::SidebarState,
    ) {
        self.ui.classic_sidebar = classic;
        let sidebar = if mode == self.reading_mode {
            sidebar
        } else {
            classic.for_mode(self.reading_mode)
        };
        self.ui.install_sidebar(sidebar);
        self.ui.toolbar_motion = Motion::settled_with_duration(1.0, TOOLBAR_MOTION_DURATION);
        self.ui.toolbar_hide_at = None;
        self.ui.opening_toolbar_pending = true;
    }

    pub(crate) fn mark_open_presented(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.opening_prefetch_pending) {
            self.prefetch();
        }
        if std::mem::take(&mut self.ui.opening_toolbar_pending) {
            if !self.ui.toolbar_hovered
                && !matches!(
                    self.ui.overlay,
                    ReaderOverlay::Menu | ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode
                )
            {
                self.ui.schedule_toolbar_hide(Instant::now());
            }
            self.request_frame_repaint(ctx);
        }
    }

    pub(crate) fn memory_stats(&self) -> (rebook_reader::ReaderCacheStats, usize) {
        (self.reader.cache_stats(), self.page_scene_cache_bytes())
    }
    pub(crate) fn startup_error(&self) -> Option<&str> {
        self.error.as_deref().or(self.reopen_error.as_deref())
    }
    fn capture_focus_reflow_anchor(&self, kind: FocusReflowKind) -> Option<FocusReflowAnchor> {
        if !self.is_focus_mode() {
            return None;
        }
        let viewport = self.scroll_viewport?;
        let layout = self.scroll_section.as_ref()?;
        let unit = self.focus_units.get(self.focus_unit_index)?;
        let padding = self.scroll_content_padding(viewport.size.y);
        let visible_top = viewport.offset_y - padding;
        let mut range = unit.paint_ranges.first()?.clone();
        #[cfg(debug_assertions)]
        let previous_lines = self
            .focus_units
            .iter()
            .take(self.focus_unit_index)
            .rev()
            .take(8)
            .flat_map(|unit| unit.paint_ranges.iter())
            .map(|range| (range.clone(), layout.source_line_rects(range)))
            .collect();
        if let Some((start, end)) = image_caption_scroll_bounds(unit, viewport.size.y) {
            return Some(FocusReflowAnchor {
                viewport,
                section_index: layout.section_index,
                reading_unit_index: layout.reading_unit_index,
                range,
                screen_y: 0.0,
                uses_baseline: false,
                stationary_viewport: None,
                #[cfg(debug_assertions)]
                previous_lines,
                #[cfg(debug_assertions)]
                previous_offset: viewport.offset_y,
                image_progress: Some(
                    ((viewport.offset_y - start) / (end - start).max(1.0)).clamp(0.0, 1.0),
                ),
            });
        }
        let top = layout.source_top(&range)?;
        if top < visible_top {
            // Resolve a real text cluster at the visible top, not a percentage of
            // the paragraph: sentence splitting changes its height non-uniformly.
            let (page_index, page_y) =
                layout.page_at_content_y(visible_top.max(unit.rect.top()))?;
            let page = &layout.pages[page_index].page;
            let hit = page.hit_test_text(unit.rect.left(), page_y, false)?;
            let bytes = if hit.cluster_start < hit.cluster_end {
                hit.cluster_start..hit.cluster_end
            } else {
                // Inexact hit testing returns a cursor, not a selected cluster.
                // Resolve a real UTF-8 character so an empty selection cannot
                // discard the visible anchor inside a long paragraph.
                let text = page.text_region_text(hit.region_index)?;
                let visible = page.text_region_visible_range(hit.region_index)?;
                let start = hit.byte_index.clamp(visible.start, visible.end);
                if let Some(character) = text.get(start..visible.end)?.chars().next() {
                    start..start + character.len_utf8()
                } else {
                    let (index, _) = text.get(visible.clone())?.char_indices().next_back()?;
                    visible.start + index..visible.end
                }
            };
            let fragment = page.selection_fragment(hit.region_index, bytes)?;
            if !unit
                .paint_ranges
                .iter()
                .any(|r| source_range_contains_anchor(r, &fragment.range.start))
            {
                return None;
            }
            range = fragment.range;
        }
        let baseline = layout.source_baseline(&range);
        let anchor_y = baseline.or_else(|| layout.source_top(&range))?;
        Some(FocusReflowAnchor {
            viewport,
            section_index: layout.section_index,
            reading_unit_index: layout.reading_unit_index,
            range,
            screen_y: anchor_y + padding - viewport.offset_y,
            uses_baseline: baseline.is_some(),
            // Sentence splitting changes this paragraph in place. Keep the whole
            // viewport stationary when its beginning is still visible, so earlier
            // text does not move to compensate for this paragraph's line metrics.
            stationary_viewport: (kind == FocusReflowKind::ParagraphStructure
                && top >= visible_top
                && top < visible_top + viewport.size.y)
                .then_some(viewport),
            #[cfg(debug_assertions)]
            previous_lines,
            #[cfg(debug_assertions)]
            previous_offset: viewport.offset_y,
            image_progress: None,
        })
    }

    fn restore_focus_reflow_anchor(
        &mut self,
        layout: &ScrollSectionLayout,
        viewport_height: f32,
    ) -> Option<f32> {
        let anchor = self.focus_reflow_anchor.take()?;
        if !self.is_focus_mode()
            || anchor.section_index != layout.section_index
            || anchor.reading_unit_index != layout.reading_unit_index
        {
            return None;
        }
        if let Some(progress) = anchor.image_progress {
            let unit = self.focus_units.get(self.focus_unit_index)?;
            if unit
                .paint_ranges
                .iter()
                .any(|range| range.start == anchor.range.start)
            {
                return Some(unit.image_progress_offset(viewport_height, progress));
            }
            return None;
        }
        let top = if anchor.uses_baseline {
            layout.source_baseline(&anchor.range)?
        } else {
            layout.source_top(&anchor.range)?
        };
        let stationary = anchor
            .stationary_viewport
            .filter(|viewport| (viewport.size.y - viewport_height).abs() <= MOTION_EPSILON);
        let offset = stationary.map_or_else(
            || reflow_anchor_offset(top, anchor.screen_y, viewport_height, layout.content_height),
            |viewport| {
                viewport.offset_y.clamp(
                    0.0,
                    (focus_scroll_content_height(layout.content_height, viewport_height)
                        - viewport_height)
                        .max(0.0),
                )
            },
        );
        #[cfg(debug_assertions)]
        {
            use crate::diagnostics::{Field, log};
            log(
                "reader.reflow.restore",
                &[
                    Field::Detail("node", &anchor.range.start.node),
                    Field::Usize("section", layout.section_index),
                    Field::Bool("stationary", stationary.is_some()),
                    Field::F32("before_offset", anchor.previous_offset),
                    Field::F32("after_offset", offset),
                    Field::F32("offset_delta", offset - anchor.previous_offset),
                    Field::F32("height", viewport_height),
                ],
            );
            for (range, before) in &anchor.previous_lines {
                let after = layout.source_line_rects(range);
                let mut min = f32::INFINITY;
                let mut max = f32::NEG_INFINITY;
                let deltas = before
                    .iter()
                    .zip(&after)
                    .map(|(a, b)| b.top() - a.top())
                    .collect::<Vec<_>>();
                for delta in &deltas {
                    min = min.min(*delta);
                    max = max.max(*delta);
                }
                let sample = before
                    .iter()
                    .zip(&after)
                    .take(8)
                    .map(|(a, b)| format!("{:.3}>{:.3}", a.top(), b.top()))
                    .collect::<Vec<_>>()
                    .join(",");
                log(
                    "reader.reflow.previous_lines",
                    &[
                        Field::Detail("node", &range.start.node),
                        Field::Usize("before_lines", before.len()),
                        Field::Usize("after_lines", after.len()),
                        Field::F32("doc_delta_min", if deltas.is_empty() { 0.0 } else { min }),
                        Field::F32("doc_delta_max", if deltas.is_empty() { 0.0 } else { max }),
                        Field::F32("scroll_delta", offset - anchor.previous_offset),
                        Field::Detail("sample_y", &sample),
                    ],
                );
            }
        }
        Some(offset)
    }

    /// Rebuilds the classic scroll offset after a viewport reflow so the
    /// anchored cluster stays at the same screen position instead of the view
    /// rewinding to the paragraph's start.
    fn restore_classic_reflow_anchor(
        &mut self,
        layout: &ScrollSectionLayout,
        viewport_height: f32,
    ) -> Option<f32> {
        let anchor = self.focus_reflow_anchor.take()?;
        // The range includes its spine id. A sliding window may now start
        // in a different unit even though it contains the exact same source.
        if self.is_focus_mode() || !self.is_scroll_mode() {
            return None;
        }
        let top = if anchor.uses_baseline {
            layout.source_baseline(&anchor.range)?
        } else {
            layout.source_top(&anchor.range)?
        };
        let padding = self.scroll_content_padding(viewport_height);
        Some((top + padding - anchor.screen_y).max(0.0))
    }

    pub(crate) fn fixed_canvas(&self) -> bool {
        self.reader.book().is_fixed_canvas()
    }

    fn focus_mode_allowed(&self) -> bool {
        if self.fixed_canvas() { return false; }
        self.format != BookFormat::Pdf
            || self
                .pdf_ocr_controller
                .as_ref()
                .is_some_and(|controller| controller.is_reflow_enabled())
    }

    fn is_focus_mode(&self) -> bool {
        self.reading_mode == ReadingMode::Focus
    }

    fn is_scroll_mode(&self) -> bool {
        self.reader.style().spread == SpreadMode::Scroll
    }

    fn scroll_content_padding(&self, viewport_height: f32) -> f32 {
        if self.is_focus_mode() {
            viewport_height * 0.5
        } else {
            0.0
        }
    }

    fn current_scroll_layout(
        &mut self,
    ) -> Result<Arc<ScrollSectionLayout>, rebook_reader::ReaderError> {
        let physical = self.pdf_zoom_enabled();
        let classic = !self.is_focus_mode() && self.is_scroll_mode();
        if let Some(layout) = &self.scroll_section
            && layout.classic.is_some() == classic
            && if classic {
                let current = self.reader.current_page();
                layout.pages.iter().any(|entry| std::ptr::eq(entry.page.as_ref(), current))
            } else {
                (physical || layout.section_index == self.reader.current_reading_unit_sections().start)
                    && layout.reading_unit_index == self.reader.reading_unit_location().index
            }
        {
            return Ok(Arc::clone(layout));
        }
        let layout = Arc::new(ScrollSectionLayout::initial(&mut self.reader, classic, physical)?);
        self.scroll_section = Some(Arc::clone(&layout));
        Ok(layout)
    }

    fn resolve_semantic_scope_footnotes(&mut self, blocks: &[Block], index: usize) -> Vec<FocusFootnote> {
        let Some(block) = blocks.get(index) else { return Vec::new() };
        if self.reader.style().typesetting.mode != rebook_layout::TypesettingMode::Unified {
            return self.resolve_focus_footnotes(block);
        }
        let refs: Vec<_> = blocks.iter().collect();
        let groups = rebook_layout::semantic_list_groups(&refs);
        let Some(group) = groups.into_iter().find(|group| group.contains(&index)) else {
            return self.resolve_focus_footnotes(block);
        };
        let mut scoped = blocks[group].to_vec();
        rebook_layout::number_list_footnotes(&mut scoped);
        scoped.iter().filter(|block| block_source_range(block).is_some())
            .flat_map(|block| self.resolve_focus_footnotes(block)).collect()
    }

    fn resolve_focus_footnotes(&mut self, block: &Block) -> Vec<FocusFootnote> {
        let block_identity = block_source_range(block).map(rebook_publication::source_block_identity);
        let mut notes: Vec<_> = block_focus_footnotes(block)
            .into_iter()
            .enumerate()
            .filter_map(|(slot, source)| match source {
                FocusFootnoteSource::Citation {
                    text,
                    source,
                    number,
                    display_number,
                } => Some(FocusFootnote {
                    owner: None,
                    stable_id: Some(egui::Id::unique((
                        "citation",
                        &source.start.spine,
                        &source.start.node,
                        number,
                    ))),
                    text,
                    number: display_number,
                    citation: Some((source, number)),
                }),
                FocusFootnoteSource::Inline(text, number) => Some(FocusFootnote {
                    owner: None,
                    stable_id: Some(egui::Id::unique(("inline-note-slot", block_identity, slot))),
                    text,
                    number,
                    citation: None,
                }),
                FocusFootnoteSource::Reference {
                    marker,
                    target,
                    number,
                } => {
                    let id = egui::Id::unique((
                        "linked-note-slot",
                        block_identity,
                        target.path(),
                        target.fragment(),
                        &marker,
                        slot,
                    ));
                    self.footnote_loader.register(id, target, marker);
                    Some(FocusFootnote {
                        owner: None,
                        stable_id: Some(id),
                        number,
                        citation: None,
                        text: self
                            .language
                            .text("正在读取脚注…", "Loading footnote…")
                            .to_owned(),
                    })
                }
            })
            .collect();
        if notes.is_empty() {
            return notes;
        }
        // Text blocks may already carry list-wide ordinals. Re-numbering one
        // item here would detach later notes from their painted references.
        let numbered = if matches!(block, Block::Text(_)) {
            std::borrow::Cow::Borrowed(block)
        } else {
            rebook_layout::numbered_semantic_footnotes(block)
        };
        fn collect_sources(block: &Block, out: &mut HashMap<u32, SourceRange>) {
            let mut text = |text: &TextBlock| {
                if let Some(source) = &text.source {
                    for note in text_block_focus_footnotes(text) {
                        let number = match note {
                            FocusFootnoteSource::Inline(_, number)
                            | FocusFootnoteSource::Reference { number, .. } => number,
                            FocusFootnoteSource::Citation { .. } => continue,
                        };
                        out.insert(number, source.clone());
                    }
                }
            };
            match block {
                Block::Text(t) => text(t),
                Block::Quote(q) => {
                    for t in q.body.iter().chain(q.attribution.iter()) {
                        text(t);
                    }
                }
                Block::Table(t) => {
                    for t in t.text_blocks() {
                        text(t);
                    }
                }
                Block::Figure(f) => {
                    for t in f.text_blocks() {
                        text(t);
                    }
                }
                _ => {}
            }
        }
        let mut owners = HashMap::new();
        collect_sources(&numbered, &mut owners);
        for note in &mut notes {
            if note.citation.is_none() {
                note.owner = owners.get(&note.number).cloned();
            }
        }
        notes
    }

    #[allow(
        clippy::too_many_lines,
        reason = "focus-unit construction keeps semantic, paint, and geometry ranges synchronized"
    )]
    fn rebuild_focus_units(&mut self, layout: &ScrollSectionLayout) {
        let started = Instant::now();
        self.focus_units_ready = false;
        if self.focus_selection_anchor.take().is_some() {
            self.selection_anchor = None;
            self.selection = None;
            self.selection_toolbar_visible = false;
        }
        let parsed = self.reader.current_reading_unit_content();
        let Ok(sections) = parsed else {
            self.invalidate_focus_units();
            self.focus_unit_index = 0;
            return;
        };
        let Some((_, first)) = sections.first() else {
            return;
        };
        let mut section = first.clone();
        section.blocks = sections
            .iter()
            .flat_map(|(_, section)| section.blocks.iter().cloned())
            .collect();
        if self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified {
            rebook_layout::number_list_footnotes(&mut section.blocks);
        }
        let block_sections = sections
            .iter()
            .flat_map(|(index, section)| {
                std::iter::repeat_n((*index, section), section.blocks.len())
            })
            .collect::<Vec<_>>();
        let reading_ranges = self
            .reader
            .current_reading_unit_source_ranges()
            .unwrap_or_default();
        let focus_block_index =
            focus_anchor_block_index(&section.blocks, self.focus_anchor.as_ref());
        let mut first_unit_after_anchor = None;
        let mut leading_heading_ranges = Vec::new();
        let mut pending_heading_ranges = Vec::new();
        let mut units: Vec<FocusUnit> = Vec::new();
        let mut active_list_root: Option<(usize, u8)> = None;
        for (block_index, block) in section.blocks.iter().enumerate() {
            let (source_section_index, _) = block_sections[block_index];
            if block_source_range(block).is_some_and(|range| {
                !reading_ranges.iter().any(|visible| {
                    visible == range
                        || source_range_contains_anchor(range, &visible.start)
                        || source_range_contains_anchor(visible, &range.start)
                })
            }) {
                active_list_root = None;
                pending_heading_ranges.clear();
                continue;
            }
            if block_is_footnote_definition(block) {
                active_list_root = None;
                pending_heading_ranges.clear();
                continue;
            }
            let inferred_caption_image_range = if matches!(
                block,
                Block::Text(text) if text.kind == TextBlockKind::Caption
            ) {
                block_index
                    .checked_sub(1)
                    .filter(|index| block_sections[*index].0 == source_section_index)
                    .and_then(|index| section.blocks.get(index))
                    .and_then(|block| match block {
                        Block::Image(image) if image.text_layer.is_none() => image.source.clone(),
                        _ => None,
                    })
            } else {
                None
            };
            if !rebook_app_core::focus_content::is_body(block, self.reader.style().typesetting.mode == rebook_layout::TypesettingMode::Unified)
                && !matches!(block, Block::Text(text) if text.kind.is_heading())
            {
                if !matches!(block, Block::Text(text) if text.source.is_none()
                    || matches!(text.kind, TextBlockKind::ListItem {depth, ..} if depth > 0))
                { active_list_root = None; }
                continue;
            }
            let (range, paint_ranges, text, is_image, is_table, rectangular_activation, list_depth) =
                match block {
                    Block::Text(block) => {
                        if block.kind.is_heading() {
                            active_list_root = None;
                            if let Some(range) = block.source.clone() {
                                if units.is_empty() {
                                    leading_heading_ranges.push(range.clone());
                                }
                                pending_heading_ranges.push(range);
                            }
                            continue;
                        }
                        let Some(range) = block.source.clone() else {
                            // Bilingual translation companions have no canonical
                            // source range and must not split an authored list tree.
                            continue;
                        };
                        let list_depth = match block.kind {
                            TextBlockKind::ListItem { depth, .. } => Some(depth),
                            _ => None,
                        };
                        let is_formula = self.reader.style().typesetting.mode
                            == rebook_layout::TypesettingMode::Unified
                            && rebook_layout::is_display_formula(block);
                        (
                            range.clone(),
                            vec![range],
                            text_block_focus_text(block),
                            is_formula,
                            false,
                            block.kind == TextBlockKind::Preformatted,
                            list_depth,
                        )
                    }
                    Block::Quote(quote) => {
                        let Some(range) = quote.source.clone() else {
                            continue;
                        };
                        let paint_ranges = focus_block_paint_ranges(block, &range);
                        let text = quote
                            .body
                            .iter()
                            .chain(quote.attribution.iter())
                            .map(text_block_focus_text)
                            .filter(|text| !text.trim().is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        (range, paint_ranges, text, false, false, true, None)
                    }
                    Block::Table(table) => {
                        if self.reader.style().typesetting.mode
                            == rebook_layout::TypesettingMode::Unified
                            && table
                                .visualization
                                .as_ref()
                                .is_some_and(|v| v.active && v.href.is_none())
                        {
                            continue;
                        }
                        let Some(range) = table.source.clone() else {
                            continue;
                        };
                        let paint_ranges = focus_block_paint_ranges(block, &range);
                        let text = table
                            .text_blocks()
                            .map(text_block_focus_text)
                            .collect::<Vec<_>>()
                            .join(" ");
                        (
                            range,
                            paint_ranges,
                            text,
                            self.reader.style().typesetting.mode
                                == rebook_layout::TypesettingMode::Unified
                                && table.visualization.as_ref().is_some_and(|v| v.active),
                            true,
                            false,
                            None,
                        )
                    }
                    Block::Image(image) => {
                        // Fixed-layout PDF pages are represented as images with a text
                        // layer; their paragraphs already supply the focus units. A
                        // source-backed image without a text layer is an authored block
                        // image and should occupy one step in focus navigation.
                        if image.text_layer.is_some() {
                            active_list_root = None;
                            continue;
                        }
                        let Some(range) = image.source.clone() else {
                            continue;
                        };
                        let text = if image.alt.trim().is_empty() {
                            self.language.text("图片", "Image").to_owned()
                        } else {
                            image.alt.clone()
                        };
                        (range.clone(), vec![range], text, true, false, false, None)
                    }
                    Block::Figure(figure) => {
                        let Some(range) = figure.source.clone() else {
                            continue;
                        };
                        let paint_ranges = focus_block_paint_ranges(block, &range);
                        let caption = figure.text_blocks()
                            .map(text_block_focus_text)
                            .filter(|text| !text.trim().is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let text = if caption.is_empty() {
                            figure
                                .images
                                .iter()
                                .map(|image| image.alt.trim())
                                .filter(|alt| !alt.is_empty())
                                .collect::<Vec<_>>()
                                .join("; ")
                        } else {
                            caption
                        };
                        let text = if text.is_empty() {
                            self.language.text("图片", "Image").to_owned()
                        } else {
                            text
                        };
                        {
                            fn has_table(block: &Block) -> bool {
                                match block {
                                    Block::Table(_) => true,
                                    Block::Figure(figure) => figure.body.iter().any(has_table),
                                    _ => false,
                                }
                            }
                            let is_table = figure.body.iter().any(has_table);
                            (range, paint_ranges, text, figure.body.is_empty(), is_table, !figure.body.is_empty() && !is_table, None)
                        }
                    }
                    Block::Note(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => {
                        active_list_root = None;
                        continue;
                    }
                };
            let structure_ranges = focus_block_structure_ranges(block);
            // Quotes already have their own background. Sentence splitting must
            // not replace it with the ordinary paragraph's green activation fill.
            let preserve_quote_background = matches!(block, Block::Quote(_))
                || matches!(block, Block::Text(text) if text.kind == TextBlockKind::Blockquote);
            let formula_block = is_image && matches!(block, Block::Text(_));
            let structured_activation = !preserve_quote_background
                && !formula_block
                && structure_ranges.iter().any(|range| {
                    self.structure_source
                        .is_structured(&crate::plugins::ParagraphStructureKey {
                            section_index: source_section_index,
                            node: range.start.node.clone(),
                        })
                });
            let rectangular_activation = (rectangular_activation || structured_activation) && !is_table;
            if text.trim().is_empty() {
                if list_depth.is_none_or(|depth| depth == 0) {
                    active_list_root = None;
                }
                continue;
            }
            let footnotes = self.resolve_focus_footnotes(block);
            let clipboard_text = match block {
                Block::Table(table) => table_block_markdown(table),
                _ => text.clone(),
            };
            let geometry_ranges = focus_unit_geometry_ranges(
                units.is_empty(),
                &leading_heading_ranges,
                &paint_ranges,
            );
            let Some((mut rect, mut position)) = focus_unit_geometry(layout, &geometry_ranges)
            else {
                continue;
            };
            if position.section_index != source_section_index {
                if let Some((_, body_position)) = focus_unit_geometry(layout, &paint_ranges) {
                    position = body_position;
                }
            }
            let rectangular_activation_rect = rectangular_activation
                .then(|| focus_block_activation_geometry(layout, &paint_ranges))
                .flatten()
                .map(|mut bounds| {
                    if matches!(block, Block::Text(text) if matches!(text.kind, TextBlockKind::ListItem { .. }))
                        && let Some((text_bounds, _)) = focus_unit_geometry(layout, &paint_ranges)
                    {
                        // Keep the same full-height card as structured prose, but
                        // start at the source-backed list text, after its marker.
                        bounds.min.x = bounds.min.x.max(text_bounds.min.x);
                    }
                    bounds
                });
            if is_table {
                rect.max.y += FOCUS_TABLE_BOTTOM_MARGIN;
            }
            let heading_rect =
                focus_unit_geometry(layout, &pending_heading_ranges).map(|(rect, _)| rect);
            pending_heading_ranges.clear();
            let target_reached = first_unit_after_anchor.is_none()
                && focus_block_index.is_some_and(|target| block_index >= target);
            let single_image = matches!(block, Block::Image(image) if image.text_layer.is_none())
                || formula_block
                || matches!(block, Block::Figure(figure) if figure.images.len() == 1);
            let image_rect = single_image
                .then(|| single_focus_image_rect(layout, &paint_ranges))
                .flatten();
            let caption_rect = if let Block::Figure(figure) = block {
                let ranges = figure.caption_blocks()
                    .filter_map(|caption| caption.source.clone())
                    .collect::<Vec<_>>();
                focus_unit_geometry(layout, &ranges).map(|(rect, _)| rect)
            } else {
                None
            };
            let media_key = if let Block::Figure(figure) = block {
                figure.caption_blocks().find_map(|t| rebook_publication::media_references::caption_label(&text_block_focus_text(t)).map(|label| label.key))
            } else if let Block::Table(table) = block {
                table.before.iter().chain(&table.after).find_map(|t| rebook_publication::media_references::caption_label(&text_block_focus_text(t))
                    .filter(|label| label.key.kind == rebook_publication::media_references::MediaKind::Table).map(|label| label.key))
            } else if let Block::Text(text) = block {
                (text.kind == rebook_publication::TextBlockKind::Caption).then(|| rebook_publication::media_references::caption_label(&text_block_focus_text(text)).map(|label| label.key)).flatten()
            } else { None };
            let unit = FocusUnit {
                media_block: match block {
                    Block::Figure(_) => Some((source_section_index, rebook_publication::media_references::MediaKind::Figure)),
                    Block::Table(_) => Some((source_section_index, rebook_publication::media_references::MediaKind::Table)),
                    _ => None,
                },
                media_key,
                list_group: None,
                range,
                paint_ranges,
                structure_ranges,
                text,
                clipboard_text,
                position,
                rect,
                is_image,
                image_rect,
                caption_rect,
                heading_rect,
                is_table,
                rectangular_activation,
                structured_activation,
                rectangular_activation_rect,
                footnotes,
            };
            if let Some(image_range) = inferred_caption_image_range
                && let Some(image_index) = units.len().checked_sub(1)
                && let Some(image_unit) = units.get_mut(image_index)
                && image_unit.is_image
                && image_unit.range == image_range
            {
                if target_reached {
                    first_unit_after_anchor = Some(image_index);
                }
                merge_inferred_caption_focus_unit(image_unit, unit);
                active_list_root = None;
                continue;
            }
            if let Some(depth) = list_depth {
                if let Some(root_index) = focus_list_descendant_root(active_list_root, depth)
                    && units[root_index].range.start.spine == unit.range.start.spine
                {
                    if target_reached {
                        first_unit_after_anchor = Some(root_index);
                    }
                    merge_focus_list_descendant(&mut units[root_index], unit);
                    continue;
                }
                let root_index = units.len();
                if target_reached {
                    first_unit_after_anchor = Some(root_index);
                }
                units.push(unit);
                active_list_root = Some((root_index, depth));
            } else {
                active_list_root = None;
                if target_reached {
                    first_unit_after_anchor = Some(units.len());
                }
                units.push(unit);
            }
        }
        let current = snapshot_position(&self.snapshot);
        let fallback = first_unit_after_anchor
            .and_then(|i| units.get(i))
            .map(|u| u.range.start.clone());
        let units = focus_lists::group(
            units,
            &section.blocks,
            layout,
            self.scroll_viewport
                .map_or(INITIAL_HEIGHT as f32, |v| v.size.y),
        );
        let first_unit_after_anchor = fallback.as_ref().and_then(|anchor| {
            units.iter().position(|u| {
                u.paint_ranges
                    .iter()
                    .any(|r| source_range_contains_anchor(r, anchor))
            })
        });
        self.focus_unit_index = resolved_focus_unit_index(
            &units,
            self.focus_anchor.as_ref(),
            first_unit_after_anchor,
            current,
        );
        if let Some(unit) = units.get(self.focus_unit_index) {
            if self.focus_anchor.as_ref().is_none_or(|anchor| {
                !unit
                    .paint_ranges
                    .iter()
                    .any(|r| source_range_contains_anchor(r, anchor))
            }) {
                self.focus_anchor = Some(unit.range.start.clone());
            }
        }
        self.media_preview.clear_toolbar_items();
        self.focus_units = units;
        self.focus_units_ready = true;
        self.refresh_thought_popup(None);
        self.sync_focus_chat_session();
        self.sync_focus_selected_image();
        self.bump_scene_revision();
        if cfg!(debug_assertions) || started.elapsed() >= Duration::from_millis(16) {
            crate::diagnostics::log(
                "reader.focus.units",
                &[
                    crate::diagnostics::Field::U64(
                        "elapsed_ms",
                        started.elapsed().as_millis() as u64,
                    ),
                    crate::diagnostics::Field::Usize("units", self.focus_units.len()),
                ],
            );
        }
    }

    fn focus_unit_target_offset(&self, viewport_height: f32) -> Option<f32> {
        let unit = self.focus_units.get(self.focus_unit_index)?;
        Some(unit.target_offset(viewport_height))
    }

    fn animate_focus_scroll_to(&mut self, target: f32) {
        // A second navigation input can arrive before the next motion sample
        // is displayed. Start from the offset the reader actually painted.
        let current = self.scroll_viewport.map_or(target, |viewport| viewport.offset_y);
        let mut motion = Motion::settled_with_curve(
            current,
            focus_scroll_duration(target - current),
            MotionCurve::EaseInOut,
        );
        motion.animate_to(target);
        self.ui.focus_scroll_motion = Some(motion);
        self.ui.last_motion_tick = Some(Instant::now());
    }

    fn scroll_within_tall_focus_unit(&mut self, direction: PageDirection) -> bool {
        let Some(viewport) = self.scroll_viewport else {
            return false;
        };
        let Some(unit) = self.focus_units.get(self.focus_unit_index) else {
            return false;
        };
        let padding = self.scroll_content_padding(viewport.size.y);
        // advance_motion clears the finished motion before ScrollArea applies
        // its final offset. Prefer that pending endpoint over last frame's view.
        let logical_offset = self
            .ui
            .focus_scroll_motion
            .map(|motion| motion.target)
            .or(self.focus_target_offset)
            .unwrap_or(viewport.offset_y);
        let retained_origin =
            self.focus_overflow_origin
                .as_ref()
                .and_then(|(range, rect, size, origin)| {
                    (range == &unit.range && *rect == unit.rect && *size == viewport.size)
                        .then_some(*origin)
                });
        let image_bounds = image_caption_scroll_bounds(unit, viewport.size.y);
        let Some((top, bottom)) = image_bounds.or_else(|| {
            focus_navigation_scroll_bounds(
                unit.rect,
                viewport.size.y,
                padding,
                logical_offset,
                retained_origin,
            )
        }) else {
            self.focus_overflow_origin = None;
            return false;
        };
        self.focus_overflow_origin = Some((
            unit.range.clone(),
            unit.rect,
            viewport.size,
            retained_origin.unwrap_or(logical_offset),
        ));
        if self.ui.focus_scroll_motion.is_some_and(|motion| {
            motion.is_animating()
                && ((image_bounds.is_some() && (motion.target - top).abs() <= MOTION_EPSILON)
                    || match direction {
                        PageDirection::Previous => motion.target <= top + MOTION_EPSILON,
                        PageDirection::Next => motion.target >= bottom - MOTION_EPSILON,
                    })
        }) {
            // Repeated key events must not cross a block boundary before the
            // viewport has actually reached the animated edge.
            return true;
        }
        let current = logical_offset.clamp(top, bottom);
        let Some(target) = unit.navigation_target(current, viewport.size.y, top, bottom, direction)
        else {
            return false;
        };
        crate::diagnostics::log(
            "focus.scroll.step",
            &[
                crate::diagnostics::Field::Usize("unit", self.focus_unit_index),
                crate::diagnostics::Field::F32("current", current),
                crate::diagnostics::Field::F32("view", viewport.offset_y),
                crate::diagnostics::Field::F32("top", top),
                crate::diagnostics::Field::F32("bottom", bottom),
                crate::diagnostics::Field::F32("target", target),
                crate::diagnostics::Field::F32("height", viewport.size.y),
                crate::diagnostics::Field::Bool("image_anchor", image_bounds.is_some()),
            ],
        );
        self.animate_focus_scroll_to(target);
        true
    }

    fn invalidate_focus_units(&mut self) {
        self.footnote_loader.reset();
        self.media_preview.clear_toolbar_items();
        self.focus_units.clear();
        self.focus_units_ready = false;
    }

    fn move_focus_unit(&mut self, direction: PageDirection) {
        // Translation and AI layout refreshes clear units before the UI rebuilds
        // them. That transient state is not an empty chapter or a chapter edge.
        if !self.focus_units_ready {
            return;
        }
        self.cancel_text_selection();
        match focus_navigation_destination(self.focus_units.len(), self.focus_unit_index, direction)
        {
            FocusNavigationDestination::AdjacentSection => {
                self.go_to_adjacent_section(direction);
            }
            FocusNavigationDestination::Unit(index) => {
                self.set_focus_unit(index);
                // Reverse entry into a long list item starts at its last screen,
                // so repeated Up steps read it backwards instead of skipping it.
                if direction == PageDirection::Previous
                    && let Some(viewport) = self.scroll_viewport
                    && let Some(unit) = self
                        .focus_units
                        .get(index)
                        .filter(|u| u.list_group.is_some())
                    && let Some((_, bottom)) = oversized_focus_unit_scroll_bounds(
                        unit.rect,
                        viewport.size.y,
                        self.scroll_content_padding(viewport.size.y),
                    )
                {
                    self.animate_focus_scroll_to(bottom);
                }
            }
        }
    }

    fn select_focus_unit(&mut self, index: usize) {
        self.cancel_text_selection();
        self.set_focus_unit(index);
    }

    fn set_focus_unit(&mut self, index: usize) {
        if index == self.focus_unit_index || index >= self.focus_units.len() {
            self.sync_focus_selected_image();
            return;
        }
        self.close_thought_popup();
        self.ui.focus_actions_visible = false;
        self.annotation_note_draft = None;
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.focus_toc_override = None;
        self.semantic_layout.viewport_anchor = None;
        self.resume_content_after_navigation();
        self.focus_unit_index = index;
        self.focus_overflow_origin = None;
        self.focus_anchor = self
            .focus_units
            .get(index)
            .map(|unit| unit.range.start.clone());
        self.sync_focus_chat_session();
        self.sync_focus_selected_image();
        if let Some(target) = self
            .scroll_viewport
            .and_then(|viewport| self.focus_unit_target_offset(viewport.size.y))
        {
            self.animate_focus_scroll_to(target);
        }
        self.bump_scene_revision();
        self.save_navigation_progress();
    }

    fn extend_focus_selection(&mut self, direction: PageDirection) {
        let anchor = self.focus_selection_anchor.unwrap_or(self.focus_unit_index);
        let FocusNavigationDestination::Unit(index) =
            focus_navigation_destination(self.focus_units.len(), self.focus_unit_index, direction)
        else {
            return;
        };
        if self.focus_selection_anchor.is_none() {
            self.cancel_text_selection();
            self.focus_selection_anchor = Some(anchor);
        }
        self.set_focus_unit(index);
        self.update_focus_semantic_selection(anchor, index);
    }

    fn update_focus_semantic_selection(&mut self, anchor: usize, focus: usize) {
        self.annotation_note_draft = None;
        self.selected_highlight_id = None;
        if anchor == focus {
            self.selection = None;
            self.selection_toolbar_visible = false;
            self.sync_focus_selected_image();
            self.bump_scene_revision();
            return;
        }
        let (start, end) = ordered_focus_selection_bounds(anchor, focus);
        let Some(units) = self.focus_units.get(start..=end) else {
            return;
        };
        let ranges = units
            .iter()
            .flat_map(|unit| unit.paint_ranges.iter().cloned())
            .collect::<Vec<_>>();
        let text = units
            .iter()
            .map(|unit| unit.clipboard_text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if ranges.is_empty() || text.is_empty() {
            return;
        }
        let rects = self
            .scroll_section
            .as_ref()
            .and_then(|layout| {
                self.focus_units.get(focus).and_then(|unit| {
                    focus_unit_selection_endpoint_rect(layout, unit, focus > anchor)
                })
            })
            .into_iter()
            .collect();
        self.selection = Some(ReaderSelection {
            ranges,
            text,
            rects,
        });
        self.selection_toolbar_visible = true;
        self.selected_image = None;
        self.bump_scene_revision();
    }

    fn focus_action_units(&self) -> &[FocusUnit] {
        if self.selection.is_some()
            && let Some(anchor) = self.focus_selection_anchor
        {
            let (start, end) = ordered_focus_selection_bounds(anchor, self.focus_unit_index);
            return self.focus_units.get(start..=end).unwrap_or_default();
        }
        self.focus_units
            .get(self.focus_unit_index..=self.focus_unit_index)
            .unwrap_or_default()
    }

    fn focus_has_annotatable_units(&self) -> bool {
        self.focus_action_units().iter().any(|unit| !unit.is_image)
    }

    fn focus_has_structurable_units(&self) -> bool {
        self.focus_action_units()
            .iter()
            .any(|unit| !unit.structure_ranges.is_empty())
    }

    fn active_focus_image_bounds(&self) -> Vec<(ReaderPosition, egui::Rect)> {
        let Some(unit) = self
            .focus_units
            .get(self.focus_unit_index)
            .filter(|unit| unit.is_image)
        else {
            return Vec::new();
        };
        let Some(layout) = &self.scroll_section else {
            return Vec::new();
        };
        layout
            .pages
            .iter()
            .flat_map(|page| {
                page.page
                    .image_source_rects(&unit.paint_ranges)
                    .into_iter()
                    .map(|rect| {
                        (
                            page.position,
                            egui::Rect::from_min_max(
                                egui::pos2(rect.x0 as f32, rect.y0 as f32),
                                egui::pos2(rect.x1 as f32, rect.y1 as f32),
                            ),
                        )
                    })
            })
            .collect()
    }

    fn sync_focus_selected_image(&mut self) {
        // A figure's activation rectangle includes its caption, which can move
        // across pages or grow when sentence structure is applied. Hit the
        // actual source-backed image instead of the combined rectangle center.
        let Some((position, bounds)) = self.active_focus_image_bounds().into_iter().next() else {
            self.selected_image = None;
            return;
        };
        let image = self
            .reader
            .image_at_page(position, bounds.center().x, bounds.center().y)
            .ok()
            .flatten();
        if let Some(image) = image {
            if self
                .selected_image
                .as_ref()
                .is_some_and(|selected| selected.matches(&image, true))
            {
                return;
            }
            self.invalidate_page_scene(position);
            self.selected_image = SelectedImage::from_reader_image(&image, true).ok();
        } else {
            self.selected_image = None;
        }
    }

    fn scroll_page_coordinates(&self, x: f32, y: f32) -> Option<(ReaderPosition, f32, f32)> {
        let viewport = self.scroll_viewport?;
        let layout = self.scroll_section.as_ref()?;
        let padding = self.scroll_content_padding(viewport.size.y);
        let (index, local_y) = layout.page_at_content_y(viewport.offset_y + y - padding)?;
        // Hit testing an unloaded fixed page must not wait for its background
        // raster. The normal viewport materialization path publishes it later.
        if layout.pages[index].placeholder {
            return None;
        }
        Some((layout.pages[index].position, x, local_y))
    }

    fn update_scroll_viewport(&mut self, ctx: &egui::Context, viewport: ScrollViewportState) {
        let scroll_started = Instant::now();
        let previous_viewport = self.scroll_viewport;
        let height_changed = previous_viewport
            .is_some_and(|previous| focus_viewport_height_changed(previous.size, viewport.size));
        // The exact focus stop can be a fraction of a pixel past the last
        // snapped frame. Render it once, even for a very small correction.
        let offset_tolerance = if self.is_focus_mode() { 0.0 } else { 0.1 };
        let changed = previous_viewport.is_none_or(|previous| {
            (previous.offset_y - viewport.offset_y).abs() > offset_tolerance
                || previous.size != viewport.size
        });
        let sidebar_jump = self.thought_popup.as_mut().is_some_and(|popup| {
            if let interaction::ThoughtPopupOrigin::Sidebar { jumping } = &mut popup.origin {
                std::mem::take(jumping)
            } else {
                false
            }
        });
        if !self.is_focus_mode()
            && !sidebar_jump
            && previous_viewport.is_some_and(|previous| {
                (previous.offset_y - viewport.offset_y).abs() > offset_tolerance
            })
        {
            self.close_thought_popup();
        }
        self.scroll_viewport = Some(viewport);
        if changed {
            self.bump_scene_revision();
        }
        if self.is_focus_mode()
            && height_changed
            && self.semantic_layout.viewport_anchor.is_none()
            && let Some(previous) = previous_viewport
            && let Some(unit) = self.focus_units.get(self.focus_unit_index)
        {
            let current_offset = self
                .ui
                .focus_scroll_motion
                .map_or(previous.offset_y, |motion| motion.value);
            self.focus_target_offset =
                Some(unit.offset_after_resize(previous.size.y, viewport.size.y, current_offset));
            self.ui.focus_scroll_motion = None;
            ctx.request_repaint();
        }

        let (visible_position, placeholder_positions) = if self.is_focus_mode() {
            (
                self.focus_units
                    .get(self.focus_unit_index)
                    .map(|unit| unit.position),
                Vec::new(),
            )
        } else if let Some(layout) = self.scroll_section.as_ref() {
            let visible_position = layout.first_visible_page(viewport.offset_y.max(0.0));
            let placeholders = layout
                .visible_pages(viewport)
                .into_iter()
                .filter(|position| {
                    layout
                        .pages
                        .iter()
                        .any(|entry| entry.position == *position && entry.placeholder)
                })
                .take(2)
                .collect();
            (visible_position, placeholders)
        } else {
            (None, Vec::new())
        };
        let visible_was_placeholder =
            visible_position.is_some_and(|position| placeholder_positions.contains(&position));
        let mut ready_placeholders = Vec::new();
        let mut materialization_pending = false;
        for position in placeholder_positions {
            match self.reader.try_materialize_position(position) {
                Ok(true) => ready_placeholders.push(position),
                Ok(false) => materialization_pending = true,
                Err(error) => {
                    self.error = Some(format!("加载 PDF 页面失败：{error}"));
                    break;
                }
            }
        }
        let materialized_visible_pages = !ready_placeholders.is_empty();
        if materialized_visible_pages {
            self.invalidate_page_scenes();
        }
        if materialization_pending {
            crate::ui::request_repaint_in(ctx, Duration::from_millis(50));
        }
        let current = ReaderPosition {
            section_index: self.snapshot.location.section_index,
            segment_index: self.snapshot.location.segment_index,
            page_index: self.snapshot.location.page_index,
        };
        let visible_is_pending = visible_position.is_some_and(|position| {
            visible_was_placeholder && !ready_placeholders.contains(&position)
        });
        let pdf_preserving=self.pdf_zoom_enabled() && self.pdf_zoom.progress_lock.is_some_and(|offset|(offset-viewport.offset_y).abs()<0.1);
        if !pdf_preserving { self.pdf_zoom.progress_lock=None; }
        if let Some(position) = visible_position
            && !pdf_preserving
            && position != current
            && !visible_is_pending
        {
            let updated = if let Some(entry) = self.scroll_section.as_ref()
                .filter(|layout| layout.classic.is_some())
                .and_then(|layout| layout.pages.iter().find(|entry| entry.position == position))
            {
                self.focus_toc_override = None;
                self.reader.set_scroll_position(entry)
            } else {
                self.reader.set_visible_position(position)
            };
            match updated {
                Ok(snapshot) => {
                    self.install_snapshot(snapshot);
                    if self.is_focus_mode() {
                        if previous_viewport.is_some_and(|previous| previous.size == viewport.size
                            && (previous.offset_y - viewport.offset_y).abs() > 0.1)
                            && let Some(store) = &self.progress_store
                        {
                            store.wake().allow_progress(&self.book_id);
                        }
                        self.persist_progress();
                    }
                }
                Err(error) => self.error = Some(format!("更新滑动阅读位置失败：{error}")),
            }
        }
        if (changed || materialized_visible_pages)
            && !self
                .ui
                .focus_scroll_motion
                .is_some_and(Motion::is_animating)
        {
            self.queue_visible_section_translation();
        }
        if scroll_started.elapsed().as_millis() >= 16 {
            crate::diagnostics::log(
                "reader.scroll_slow",
                &[
                    crate::diagnostics::Field::F32(
                        "elapsed_ms",
                        scroll_started.elapsed().as_secs_f32() * 1000.0,
                    ),
                    crate::diagnostics::Field::Bool(
                        "materialization_pending",
                        materialization_pending,
                    ),
                    crate::diagnostics::Field::Usize("ready_pages", ready_placeholders.len()),
                ],
            );
        }
    }

    pub(crate) fn update_save_job(&mut self) -> Box<dyn FnOnce() -> Result<(), String> + Send> {
        self.statistics.flush_pending();
        let pending = self.progress_save();
        Box::new(move || {
            if let Some(save) = pending {
                save.save().map_err(|e| e.to_string())?;
            }
            crate::statistics::flush_checked()
        })
    }

    pub(crate) fn activate_sync_reader(&self) {
        if let Some(store)=&self.progress_store {store.wake().active(Some(self.book_id.clone()));}
    }
    pub(crate) fn cloud_resume_matches(&self,offer:&rebook_app_core::sync::ResumeOffer)->bool {
        self.book_id==offer.book_id&&self.progress_locator()==offer.baseline
    }
    pub(crate) fn resume_cloud_progress(&mut self,offer:&rebook_app_core::sync::ResumeOffer) {
        if self.cloud_resume_matches(offer) {
            self.reopen_font_locator=Some(offer.remote.locator.clone());
            self.reopen_requested=Some(self.source_path.clone());
        }
    }
    pub(crate) fn prepare_for_shutdown(&self) {
        if let Some(store)=&self.progress_store {let wake=store.wake();if wake.snapshot().active.as_deref()==Some(&self.book_id){wake.active(None);wake.changed(rebook_app_core::sync::SyncChange::Flush);}}
    }

    pub(crate) fn active_font_count(&self) -> usize {
        self.reader.font_snapshot().len()
    }

    pub(crate) fn font_selection_changed(&self, typography: &rebook_layout::ReaderTypography) -> bool {
        if self.original_pdf() {
            // An empty snapshot is deliberate, not evidence of a different
            // selection. Loaded fonts still follow global family changes.
            let script = self.source.book().metadata.writing_system();
            return self.pdf_fonts.loaded
                && self.pdf_fonts.typography.selected_families(script)
                    != typography.selected_families(script);
        }
        if !self.focus_mode_allowed(){return false}
        let style = self.reader.style();
        style.typography.selected_families(style.writing_system)
            != typography.selected_families(style.writing_system)
    }

    pub(crate) fn needs_available_fonts(&self, statuses: &[crate::fonts::Status]) -> bool {
        if self.original_pdf() && (!self.translation.enabled || !self.pdf_fonts.loaded) {
            return self.missing_font_resources();
        }
        let style = self.reader.style();
        let current = self.reader.font_snapshot();
        self.missing_font_resources()
            || style.typography.selected_families(style.writing_system).into_iter().any(|family| {
                let available = crate::fonts::catalog::indices_for_family(family).into_iter()
                    .filter(|&index| statuses.get(index) == Some(&crate::fonts::Status::Ready))
                    .count();
                available != 0 && current.iter()
                    .filter(|blob| rebook_layout::managed_font_family(blob.id()).as_deref() == Some(family))
                    .count() < available
            })
    }

    pub(crate) fn missing_font_resources(&self) -> bool { self.source.missing_font_resources() }

    pub(crate) fn has_status_notice(&self) -> bool {
        self.error.is_some() || self.notice.is_some() || self.translation.error.is_some()
    }

    pub(crate) fn is_text_settings_open(&self) -> bool {
        self.ui.overlay == ReaderOverlay::TextSettings
    }

    pub(crate) fn open_text_settings(&mut self) {
        self.ui.overlay = ReaderOverlay::TextSettings;
    }

    pub(crate) fn apply_downloaded_fonts(&mut self) {
        // Reopening uses the existing worker, source locator and cancellation
        // protocol, including fresh PDF/font/raster caches. No UI-thread reflow.
        self.reopen_font_locator = Some(self.progress_locator());
        self.reopen_requested = Some(self.source_path.clone());
    }

    pub(crate) fn take_font_reopen_locator(&mut self) -> Option<rebook_publication::LocatorV1> {
        self.reopen_font_locator.take()
    }

    pub(crate) fn take_reopen_request(&mut self) -> Option<PathBuf> {
        self.reopen_requested.take()
    }

    pub(crate) fn take_reopen_notice(&mut self) -> Option<String> {
        self.reopen_notice.take()
    }

    pub(crate) fn take_reopen_error(&mut self) -> Option<String> {
        self.reopen_error.take()
    }

    pub(crate) fn show_notice(&mut self, message: String) {
        self.notice_timer
            .show(&mut self.notice, message, Instant::now());
    }

    fn show_error(&mut self, message: String) {
        self.error_timer
            .show(&mut self.error, message, Instant::now());
    }

    fn apply_generated_toc(&mut self) -> Result<(), String> {
        let Some(draft) = self.pdf_toc.draft.as_ref() else {
            return Err("没有可应用的 AI 目录".into());
        };
        crate::generated_toc::save(&self.book_id, draft)
            .map_err(|error| format!("保存 AI 目录失败：{error}"))?;
        self.pdf_toc.editing = false;
        self.pdf_toc.draft = None;
        self.persist_progress();
        self.reopen_requested = Some(self.source_path.clone());
        Ok(())
    }

    fn edit_generated_toc(&mut self) {
        match crate::generated_toc::load(&self.book_id) {
            Ok(Some(draft)) => {
                self.pdf_toc.draft = Some(draft);
                self.pdf_toc.editing = true;
            }
            Ok(None) => {
                self.show_error("没有可编辑的 AI 目录".into());
            }
            Err(error) => {
                self.show_error(format!("读取 AI 目录失败：{error}"));
            }
        }
    }
}

struct DesktopReaderResources {
    source: Arc<dyn BookSource>,
    media_source: Option<Arc<media_links::Source>>,
    rewrite_source: Arc<RewriteBookSource>,
    translation_source: Arc<TranslationBookSource>,
    structure_source: Arc<ParagraphStructureSource>,
    semantic_source: Arc<SemanticLayoutSource>,
    pdf_ocr_controller: Option<Arc<PdfOcrSourceController>>,
    pdf_ocr_available: bool,
    pdf_ocr_mode: PdfOcrViewMode,
    cover: Option<CoverSource>,
    format: BookFormat,
    book_id: String,
    display_metadata: BookDisplayMetadata,
    pdf_metadata_missing: PdfMetadataMissing,
    highlight_store: HighlightStore,
    highlights: Vec<StoredHighlight>,
    progress_store: Option<SyncStore>,
    restored_source_range: Option<SourceRange>,
    plugin_settings: PluginSettings,
    language: AppLanguage,
    reading_mode: ReadingMode,

    configured_typesetting: ReaderTypesetting,
    focus_style: FocusStyle,
    hide_cursor_in_focus_mode: bool,
    selection_granularity: SelectionGranularity,
    shortcuts: ShortcutPreferences,
    sync_settings: SyncSettings,
    sync_password: String,
    source_path: PathBuf,
}

#[derive(Clone)]
struct SearchTask {
    source: Arc<dyn BookSource>,
    query: String,
}

pub(crate) type SearchTaskMessage = TaskResult<Vec<BookSearchResult>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusedMarkKind {
    Search,
    Assistant,
    ChatSelection,
}

#[derive(Clone, Debug)]
struct FocusedMark {
    ranges: Vec<SourceRange>,
    kind: FocusedMarkKind,
}

impl FocusedMark {
    fn search(range: SourceRange) -> Self {
        Self {
            ranges: vec![range],
            kind: FocusedMarkKind::Search,
        }
    }

    fn assistant(ranges: Vec<SourceRange>) -> Self {
        Self {
            ranges,
            kind: FocusedMarkKind::Assistant,
        }
    }

    fn color(&self) -> Color {
        match self.kind {
            FocusedMarkKind::Search => SEARCH_MARK_COLOR,
            FocusedMarkKind::Assistant | FocusedMarkKind::ChatSelection => ASSISTANT_MARK_COLOR,
        }
    }
}

#[derive(Default)]
struct SearchUiState {
    query: String,
    focus_input: bool,
    results: Vec<BookSearchResult>,
    cards: search_results::SearchResults,
    status: String,
    task: TaskSlot<SearchTask>,
}

#[derive(Clone)]
struct ChatTask {
    cancel: Arc<tokio::sync::Notify>,
    session_id: u64,
    source: Arc<dyn BookSource>,
    format: BookFormat,
    kind: ChatRequestKind,
    book_id: String,
    selection: Option<crate::plugins::ChatSelection>,
    annotations: Vec<StoredHighlight>,
    settings: PluginSettings,
    history: Vec<ChatTurn>,
    question: String,
    current: ChatReadingContext,
    response_language: String,
}

pub(crate) struct ChatTaskMessage {
    pub(crate) id: u64,
    pub(crate) session_id: u64,
    pub(crate) result: Result<ChatResponse, String>,
}

pub(crate) struct ChatStreamMessage {
    pub(crate) id: u64,
    pub(crate) session_id: u64,
    pub(crate) content: crate::plugins::ChatStreamEvent,
}

struct ChatStreamingState {
    thinking_seconds: Option<u64>,
    started: Instant,
    task_id: u64,
    content: String,
    progress: Vec<String>,
    reasoning_index: Option<usize>,
    tools: HashMap<String, usize>,
}

struct ChatUiState {
    paste_task: TaskSlot<usize>,
    popup_footer_height: f32,
    web_search_enabled: Option<bool>,
    session_id: u64,
    input: String,
    cursor_char_index: usize,
    suggestion_index: usize,
    suggestions_dismissed: bool,
    move_cursor_to_end: bool,
    /// Images pasted into the composer; they join the next message and are
    /// cleared when it is sent.
    pending_images: Vec<crate::plugins::chat_media::PendingChatImage>,
    /// Composer widget from the last frame it was shown, used to route a
    /// pasted image to the panel that owns the keyboard.
    composer_id: Option<egui::Id>,
    /// Height the error line, the confirmation list and the composer took
    /// below the transcript in the last frame they were drawn. The transcript
    /// is given what the panel has left, so a taller composer cannot push its
    /// input row out of the window. Zero until the first frame measures it.
    footer_height: f32,
    references: Vec<ChatReference>,
    reference_options_location: Option<(usize, usize, usize)>,
    reference_options: Vec<ChatReference>,
    messages: Vec<ChatTurn>,
    pending_annotation_actions: Vec<crate::plugins::ChatAnnotationAction>,
    streaming: Option<ChatStreamingState>,
    error: Option<String>,
    error_timer: TransientMessageTimer,
    task: TaskSlot<ChatTask>,
    pending_keyboard_scroll_delta: f32,
}

impl Default for ChatUiState {
    fn default() -> Self {
        Self {
            paste_task: TaskSlot::default(),
            popup_footer_height: 0.0,
            web_search_enabled: None,
            session_id: NEXT_CHAT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            input: String::new(),
            cursor_char_index: 0,
            suggestion_index: 0,
            suggestions_dismissed: false,
            move_cursor_to_end: false,
            pending_images: Vec::new(),
            composer_id: None,
            footer_height: 0.0,
            references: Vec::new(),
            reference_options_location: None,
            reference_options: Vec::new(),
            messages: Vec::new(),
            pending_annotation_actions: Vec::new(),
            streaming: None,
            error: None,
            error_timer: TransientMessageTimer::default(),
            task: TaskSlot::default(),
            pending_keyboard_scroll_delta: 0.0,
        }
    }
}

impl ChatUiState {
    fn has_data(&self) -> bool {
        !self.messages.is_empty()
            || self.task.is_pending()
            || self.streaming.is_some()
            || !self.pending_annotation_actions.is_empty()
    }
}

pub(crate) struct ChatPasteMessage {
    pub session_id: u64,
    pub id: u64,
    pub result: Result<Vec<crate::plugins::chat_media::PendingChatImage>, String>,
}

#[derive(Clone)]
struct TranslationTask {
    section_index: usize,
    settings: PluginSettings,
    blocks: Vec<TranslationBlockInput>,
}

pub(crate) enum TranslationTaskMessage {
    Batch {
        id: u64,
        translations: Vec<BlockTranslation>,
    },
    Complete(TaskResult<()>),
}

#[derive(Clone)]
struct TocTranslationTask {
    toc_ids: Vec<String>,
    settings: PluginSettings,
    blocks: Vec<TranslationBlockInput>,
}

pub(crate) type TocTranslationTaskMessage = TaskResult<Vec<BlockTranslation>>;

#[derive(Clone)]
struct PdfTocTask {
    source: Arc<dyn BookSource>,
    controller: Option<Arc<PdfOcrSourceController>>,
    book_id: String,
    need_toc: bool,
    need_page_roles: bool,
    missing: PdfMetadataMissing,
    settings: PluginSettings,
}

pub(crate) enum PdfTocTaskMessage {
    Progress { id: u64, message: String },
    Complete(Box<TaskResult<crate::plugins::PdfMetadataExtraction>>),
}

#[derive(Default)]
struct PdfTocUiState {
    progress: String,
    draft: Option<GeneratedTocDraft>,
    editing: bool,
    task: TaskSlot<PdfTocTask>,
}

#[derive(Clone, Copy, Default)]
struct PdfMetadataMissing {
    title: bool,
    authors: bool,
}

impl PdfMetadataMissing {
    const fn any(self) -> bool {
        self.title || self.authors
    }
}

pub(crate) struct PdfMetadataUpdate {
    pub(crate) book_id: String,
    pub(crate) title: String,
    pub(crate) authors: Vec<String>,
}

#[derive(Clone)]
struct PdfOcrTask {
    path: PathBuf,
    book_id: String,
    page_count: usize,
    settings: PluginSettings,
    select_on_complete: bool,
}

pub(crate) enum PdfOcrTaskMessage {
    Progress {
        book_id: String,
        id: u64,
        message: String,
    },
    Complete {
        book_id: String,
        message: TaskResult<()>,
    },
}

#[derive(Clone)]
struct PdfOriginalTask {
    typography: rebook_layout::ReaderTypography,
    controller: Arc<PdfOcrSourceController>,
    target: Option<PublicationUrl>,
    mode: PdfOcrViewMode,
}

#[derive(Clone, Copy)]
enum PdfNativeAction {
    Auto,
    AutoRegenerate,
    Open,
    Regenerate,
    Ocr,
}

#[derive(Debug)]
pub(crate) enum PdfTextResult {
    Ready(Option<rebook_formats::pdf_reflow::Statistics>),
    NeedsOcr,
}

#[derive(Clone)]
struct PdfNativeTask {
    path: PathBuf,
    book_id: String,
    original: rebook_publication::Book,
    origin: TableOfContentsOrigin,
    job: String,
    action: PdfNativeAction,
    cancelled: Arc<AtomicBool>,
}

pub(crate) enum PdfNativeTaskMessage {
    Availability {
        book_id: String,
        job: String,
        message: TaskResult<bool>,
    },
    Progress {
        book_id: String,
        job: String,
        id: u64,
        page: usize,
        total: usize,
        phase: &'static str,
    },
    Complete {
        book_id: String,
        job: String,
        message: TaskResult<PdfTextResult>,
    },
}

pub(crate) struct PdfOriginalTaskMessage {
    pub(crate) book_id: String,
    pub(crate) controller: Arc<PdfOcrSourceController>,
    pub(crate) message: TaskResult<Option<Box<rebook_reader::PreparedReaderFonts>>>,
}

struct PdfOcrUiState {
    available: bool,
    mode: PdfOcrViewMode,
    progress: String,
    task: TaskSlot<PdfOcrTask>,
    original_task: TaskSlot<PdfOriginalTask>,
    native_task: TaskSlot<PdfNativeTask>,
    availability_task: TaskSlot<String>,
    native_progress: String,
    retired_sources: Vec<crate::plugins::RetiredPdfSource>,
    retired_rasters: Option<(String, bool)>,
}

impl PdfOcrUiState {
    fn new(available: bool, mode: PdfOcrViewMode) -> Self {
        Self {
            available,
            mode,
            progress: String::new(),
            task: TaskSlot::default(),
            original_task: TaskSlot::default(),
            native_task: TaskSlot::default(),
            availability_task: TaskSlot::default(),
            native_progress: String::new(),
            retired_sources: Vec::new(),
            retired_rasters: None,
        }
    }
}

impl Drop for PdfOcrUiState {
    fn drop(&mut self) {
        if let Some(task) = self.native_task.active() {
            task.cancelled.store(true, Ordering::Release);
        }
        // Closing before the next frame must not destroy a large retired PDF
        // or OCR document on the window thread.
        if !self.retired_sources.is_empty() || self.retired_rasters.is_some() {
            let retired = std::mem::take(&mut self.retired_sources);
            let rasters = self.retired_rasters.take();
            let _ = std::thread::Builder::new()
                .name("pdf-view-retire".into())
                .spawn(move || {
                    drop(retired);
                    if let Some((id, fixed)) = rasters {
                        rebook_layout::retire_publication_rasters(&id, fixed);
                    }
                });
        }
    }
}

#[derive(Default)]
struct TranslationUiState {
    enabled: bool,
    render_enabled: bool,
    error: Option<String>,
    dismiss_at: Option<Instant>,
    task: TaskSlot<TranslationTask>,
    toc_task: TaskSlot<TocTranslationTask>,
    toc_labels: HashMap<String, String>,
    canonical_titles: HashMap<String, String>,
}

impl TranslationUiState {
    fn show_error(&mut self, error: String, now: Instant) {
        self.error = Some(error);
        self.dismiss_at = Some(now + NOTICE_AUTO_DISMISS_DELAY);
    }

    fn clear_error(&mut self) {
        self.error = None;
        self.dismiss_at = None;
    }

    fn dismiss_if_due(&mut self, now: Instant) -> bool {
        if self.dismiss_at.is_none_or(|deadline| now < deadline) {
            return false;
        }
        self.clear_error();
        true
    }
}

#[derive(Default)]
struct TransientMessageTimer {
    message: Option<String>,
    dismiss_at: Option<Instant>,
}

impl TransientMessageTimer {
    fn show(&mut self, current: &mut Option<String>, message: String, now: Instant) {
        *current = Some(message);
        self.message.clone_from(current);
        self.dismiss_at = Some(now + NOTICE_AUTO_DISMISS_DELAY);
    }

    fn advance(&mut self, current: &mut Option<String>, now: Instant) -> bool {
        if self.message.as_deref() != current.as_deref() {
            self.message.clone_from(current);
            self.dismiss_at = current.as_ref().map(|_| now + NOTICE_AUTO_DISMISS_DELAY);
        }
        if self.dismiss_at.is_some_and(|deadline| now >= deadline) {
            current.take();
            self.message = None;
            self.dismiss_at = None;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy)]
enum SceneChange {
    Overlays,
    StaticContent,
}

#[derive(Clone, Copy)]
enum MarkRetention {
    Keep,
    ClearSelectedHighlight,
}

#[derive(Clone, Copy)]
enum FollowUp {
    None,
    Run,
}

#[derive(Clone, Copy)]
enum ProgressChange {
    Keep,
    Persist,
}

#[derive(Clone, Copy)]
struct SnapshotEffects {
    scene: SceneChange,
    marks: MarkRetention,
    prefetch: FollowUp,
    translation: FollowUp,
    progress: ProgressChange,
}

impl SnapshotEffects {
    const fn navigation() -> Self {
        Self {
            scene: SceneChange::Overlays,
            marks: MarkRetention::ClearSelectedHighlight,
            prefetch: FollowUp::Run,
            translation: FollowUp::Run,
            progress: ProgressChange::Persist,
        }
    }

    const fn static_content_change() -> Self {
        Self {
            scene: SceneChange::StaticContent,
            marks: MarkRetention::Keep,
            prefetch: FollowUp::Run,
            translation: FollowUp::None,
            progress: ProgressChange::Keep,
        }
    }

    const fn viewport_change() -> Self {
        Self {
            translation: FollowUp::Run,
            ..Self::static_content_change()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderOverlay {
    None,
    Menu,
    TextSettings,
    SelectionMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SidebarTab {
    #[default]
    Toc,
    Highlights,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AssistantPanel {
    Chat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AssistantPresentation {
    #[default]
    Popup,
    Sidebar,
}

#[derive(Clone, Copy, Debug)]
struct Motion {
    value: f32,
    start: f32,
    target: f32,
    elapsed: Duration,
    duration: Duration,
    curve: MotionCurve,
}

#[derive(Clone, Copy, Debug)]
enum MotionCurve {
    EaseOut,
    EaseInOut,
}

impl Motion {
    const fn settled(value: f32) -> Self {
        Self::settled_with_duration(value, MOTION_DURATION)
    }

    const fn settled_with_duration(value: f32, duration: Duration) -> Self {
        Self::settled_with_curve(value, duration, MotionCurve::EaseOut)
    }

    const fn settled_with_curve(value: f32, duration: Duration, curve: MotionCurve) -> Self {
        Self {
            value,
            start: value,
            target: value,
            elapsed: Duration::ZERO,
            duration,
            curve,
        }
    }

    fn animate_to(&mut self, target: f32) -> bool {
        if (self.target - target).abs() <= MOTION_EPSILON {
            return false;
        }
        self.start = self.value;
        self.target = target;
        self.elapsed = Duration::ZERO;
        true
    }

    fn advance(&mut self, delta: Duration) {
        if !self.is_animating() {
            return;
        }
        self.elapsed = self.elapsed.saturating_add(delta);
        let progress = if self.duration.is_zero() {
            1.0
        } else {
            (self.elapsed.as_secs_f32() / self.duration.as_secs_f32()).min(1.0)
        };
        let eased = match self.curve {
            MotionCurve::EaseOut => 1.0 - (1.0 - progress).powi(3),
            MotionCurve::EaseInOut => progress * progress * (3.0 - 2.0 * progress),
        };
        self.value = self.start + (self.target - self.start) * eased;
        if progress >= 1.0 {
            self.value = self.target;
            self.start = self.target;
            self.elapsed = Duration::ZERO;
        }
    }

    fn is_animating(self) -> bool {
        (self.value - self.target).abs() > MOTION_EPSILON
    }

    fn focus_scroll_offset(self, pixels_per_point: f32) -> f32 {
        // Keep glyphs at their starting subpixel phase so the renderer can
        // move the cached strips throughout the animation.
        let pixels = ((self.value - self.start) * pixels_per_point).round();
        (self.start + pixels / pixels_per_point)
            .clamp(self.start.min(self.target), self.start.max(self.target))
    }

    fn is_visible(self) -> bool {
        self.value > MOTION_EPSILON
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent reader overlays and interaction states are intentionally orthogonal"
)]
struct ReaderUiState {
    classic_sidebar: chrome::SidebarState,
    opening_toolbar_pending: bool,
    sidebar_open: bool,
    sidebar_pinned: bool,
    sidebar_width: f32,
    sidebar_display_width: f32,
    sidebar_tab: SidebarTab,
    toolbar_hovered: bool,
    toolbar_hide_at: Option<Instant>,
    overlay: ReaderOverlay,
    assistant_panel: Option<AssistantPanel>,
    assistant_presentation: AssistantPresentation,
    assistant_keyboard_focus: bool,
    assistant_width: f32,
    toolbar_motion: Motion,
    sidebar_motion: Motion,
    assistant_motion: Motion,
    menu_motion: Motion,
    focus_scroll_motion: Option<Motion>,
    focus_navigation_repeat: egui_view::FocusNavigationRepeat,
    last_motion_tick: Option<Instant>,
    wheel_accumulator: f32,
    last_wheel_turn: Option<Instant>,
    focus_wheel: focus_wheel::Navigation,
    expanded_toc: HashSet<String>,
    last_auto_scrolled_toc: Option<String>,
    toc_keyboard_row: Option<usize>,
    last_auto_scrolled_toc_keyboard_row: Option<usize>,
    focus_actions_visible: bool,
    focus_footnotes_visible: bool,
    focus_footnote_scroll_delta: f32,
    focus_footnote_scroll_positions: HashMap<egui::Id, f32>,
    focus_footnote_modifier_tap: egui_view::ModifierTapState,
}

impl ReaderUiState {
    fn install_sidebar(&mut self, sidebar: chrome::SidebarState) {
        self.sidebar_open = sidebar.open;
        self.sidebar_pinned = sidebar.pinned;
        self.sidebar_width = sidebar.width;
        self.sidebar_display_width = sidebar.width;
        self.sidebar_motion = Motion::settled(if sidebar.open { 1.0 } else { 0.0 });
    }

    fn set_toolbar_hovered(&mut self, hovered: bool, now: Instant) -> bool {
        if self.toolbar_hovered == hovered {
            return false;
        }
        self.toolbar_hovered = hovered;
        if hovered {
            self.reveal_toolbar(now);
        } else if !matches!(
            self.overlay,
            ReaderOverlay::Menu | ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode
        ) {
            self.schedule_toolbar_hide(now);
        }
        true
    }

    fn is_animating(&self) -> bool {
        self.toolbar_motion.is_animating()
            || self.sidebar_motion.is_animating()
            || self.assistant_motion.is_animating()
            || self.menu_motion.is_animating()
            || self.focus_scroll_motion.is_some_and(Motion::is_animating)
    }

    fn needs_motion_tick(&self) -> bool {
        self.is_animating() || self.toolbar_hide_at.is_some()
    }

    fn refresh_motion_clock(&mut self, now: Instant) {
        if self.needs_motion_tick() {
            self.last_motion_tick.get_or_insert(now);
        } else {
            self.last_motion_tick = None;
        }
    }

    fn reveal_toolbar(&mut self, now: Instant) {
        self.toolbar_hide_at = None;
        self.toolbar_motion.animate_to(1.0);
        self.refresh_motion_clock(now);
    }

    fn schedule_toolbar_hide(&mut self, now: Instant) {
        if self.opening_toolbar_pending {
            return;
        }
        if self.toolbar_motion.is_visible() || self.toolbar_motion.is_animating() {
            self.toolbar_hide_at = Some(now + TOOLBAR_HIDE_DELAY);
        }
        self.refresh_motion_clock(now);
    }

    fn overlay_visible(&self) -> bool {
        self.menu_motion.is_visible()
    }
}

impl DesktopReader {
    pub(crate) fn log_diagnostic_snapshot(&self, event: &'static str, focused: Option<bool>) {
        crate::diagnostics::log(
            event,
            &[
                crate::diagnostics::Field::Text("screen", "reader"),
                crate::diagnostics::Field::Text(
                    "focus",
                    match focused {
                        Some(true) => "true",
                        Some(false) => "false",
                        None => "unknown",
                    },
                ),
                crate::diagnostics::Field::Bool(
                    "assistant_panel",
                    self.ui.assistant_panel.is_some(),
                ),
                crate::diagnostics::Field::F32("assistant_value", self.ui.assistant_motion.value),
                crate::diagnostics::Field::F32("assistant_start", self.ui.assistant_motion.start),
                crate::diagnostics::Field::F32("assistant_target", self.ui.assistant_motion.target),
                crate::diagnostics::Field::Bool(
                    "assistant_animating",
                    self.ui.assistant_motion.is_animating(),
                ),
                crate::diagnostics::Field::F32("assistant_width", self.ui.assistant_width),
                crate::diagnostics::Field::Bool("sidebar_open", self.ui.sidebar_open),
                crate::diagnostics::Field::Bool("sidebar_pinned", self.ui.sidebar_pinned),
                crate::diagnostics::Field::F32("sidebar_width", self.ui.sidebar_width),
                crate::diagnostics::Field::F32("sidebar_value", self.ui.sidebar_motion.value),
                crate::diagnostics::Field::F32("sidebar_target", self.ui.sidebar_motion.target),
                crate::diagnostics::Field::Bool("chat_pending", self.chat.task.is_pending()),
            ],
        );
    }

    #[allow(
        clippy::too_many_lines,
        reason = "reader construction keeps all UI state defaults visible in one place"
    )]
    fn new(reader: ReaderSession, resources: DesktopReaderResources) -> Self {
        let DesktopReaderResources {
            source,
            media_source,
            rewrite_source,
            translation_source,
            structure_source,
            semantic_source,
            pdf_ocr_controller,
            pdf_ocr_available,
            pdf_ocr_mode,
            cover,
            format,
            book_id,
            display_metadata,
            pdf_metadata_missing,
            highlight_store,
            highlights,
            progress_store,
            restored_source_range,
            plugin_settings,
            language,
            reading_mode,

            configured_typesetting,
            focus_style,
            hide_cursor_in_focus_mode,
            selection_granularity,
            shortcuts,
            sync_settings,
            sync_password,
            source_path,
        } = resources;
        if let Some(store)=&progress_store {store.wake().protect_progress(&book_id);}

        // Adjacent pages are speculative. Start them only after the current
        // body has been presented, so preparation never competes with handoff.
        let error = None;
        let snapshot = reader.snapshot();
        let expanded_toc = snapshot.active_toc_path.iter().cloned().collect();
        let scroll_target_position =
            (reader.style().spread == SpreadMode::Scroll).then_some(ReaderPosition {
                section_index: snapshot.location.section_index,
                segment_index: snapshot.location.segment_index,
                page_index: snapshot.location.page_index,
            });
        let restored_focus_anchor = if reading_mode == ReadingMode::Focus {
            restored_source_range
                .as_ref()
                .map(|range| range.start.clone())
        } else {
            None
        };
        let scroll_target_source =
            if reading_mode != ReadingMode::Focus && reader.style().spread == SpreadMode::Scroll {
                restored_source_range
            } else {
                None
            };
        let mut pdf_ocr = PdfOcrUiState::new(pdf_ocr_available, pdf_ocr_mode);
        let resume_pdf_ocr = format == BookFormat::Pdf
            && plugin_settings.pdf_ocr_enabled
            && has_pending_pdf_ocr_task(&book_id, &plugin_settings).unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to inspect pending PDF OCR task");
                false
            });
        if resume_pdf_ocr {
            pdf_ocr.progress = language
                .text("正在恢复 PDF OCR 任务…", "Resuming PDF OCR task…")
                .into();
            pdf_ocr.task.begin(PdfOcrTask {
                path: source_path.clone(),
                book_id: book_id.clone(),
                page_count: pdf_ocr_controller.as_ref().map_or_else(
                    || source.book().sections.len(),
                    |c| c.original_source().book().sections.len(),
                ),
                settings: plugin_settings.clone(),
                select_on_complete: false,
            });
        }
        let pdf_visual_source = pdf_ocr_controller.as_ref().map_or_else(
            || Arc::clone(&source),
            |controller| controller.original_source(),
        );
        let mut pdf_toc = PdfTocUiState::default();
        let need_toc = needs_generated_toc(source.as_ref());
        if format == BookFormat::Pdf
            && plugin_settings.ocr_enabled
            && plugin_settings.ocr_endpoint().is_ok()
            && !(pdf_ocr.available && pdf_ocr.mode == PdfOcrViewMode::Reflow)
            && (need_toc || pdf_metadata_missing.any())
        {
            pdf_toc.progress = language
                .text("正在准备元数据提取…", "Preparing metadata extraction…")
                .into();
            pdf_toc.task.begin(PdfTocTask {
                source: pdf_visual_source,
                controller: pdf_ocr_controller.clone(),
                book_id: book_id.clone(),
                need_toc,
                need_page_roles: true,
                missing: pdf_metadata_missing,
                settings: plugin_settings.clone(),
            });
        }
        let search = SearchUiState::default();
        let footnote_fonts = reader.font_snapshot();
        let pdf_fonts = pdf_fonts::PdfFonts::new(reader.style().typography,
            pdf_ocr.mode == PdfOcrViewMode::Reflow || !footnote_fonts.is_empty());
        let configured_layout = ReadingLayout { mode: reading_mode, spread: reader.style().spread };
        let mut view = Self {
            reader,
            images: images::ImageLoader::default(),
            opening_prefetch_pending: true,
            completion: None,
            semantic_layout: Default::default(),
            statistics: crate::statistics::Tracker::new(&book_id),
            footnote_layout: footnote_layout::FootnoteRenderer::with_fonts(footnote_fonts),
            pdf_fonts,
            source,
            rewrite_source,
            translation_source,
            structure_source,
            semantic_source,
            pdf_ocr_controller,
            snapshot,
            cover,
            cover_texture: None,
            format,
            book_id,
            display_metadata,
            pdf_metadata_missing,
            highlight_store,
            highlights,
            annotation_edits: Default::default(),
            progress_store,
            selection_anchor: None,
            selection: None,
            selection_granularity,
            selection_toolbar_visible: false,
            selected_image: None,
            image_pointer_state: ImagePointerState::Idle,
            image_preview: None,
            media_preview: media_preview::MediaPreviewController::with_links(media_source),
            annotation_note_draft: None,
            selected_highlight_id: None,
            thought_popup: None,
            focused_mark: None,
            search,
            chat: ChatUiState::default(),
            book_chat: None,
            focus_chat_sessions: HashMap::new(),
            focus_chat_session_key: None,
            chat_markdown: chat_markdown::ChatMarkdownState::default(),
            translation: TranslationUiState::default(),
            pdf_toc,
            pdf_ocr,
            pdf_zoom: Default::default(),
            ui: ReaderUiState {
                classic_sidebar: chrome::SidebarState::default(),
                opening_toolbar_pending: false,
                sidebar_open: reading_mode == ReadingMode::Classic,
                sidebar_pinned: reading_mode == ReadingMode::Classic,
                sidebar_width: egui_view::SIDEBAR_WIDTH,
                sidebar_display_width: egui_view::SIDEBAR_WIDTH,
                sidebar_tab: SidebarTab::Toc,
                toolbar_hovered: false,
                toolbar_hide_at: None,
                overlay: ReaderOverlay::None,
                assistant_panel: None,
                assistant_presentation: crate::reader::AssistantPresentation::Popup,
                assistant_keyboard_focus: false,
                assistant_width: egui_view::ASSISTANT_WIDTH,
                toolbar_motion: Motion::settled_with_duration(0.0, TOOLBAR_MOTION_DURATION),
                sidebar_motion: Motion::settled(if reading_mode == ReadingMode::Classic {
                    1.0
                } else {
                    0.0
                }),
                assistant_motion: Motion::settled(0.0),
                menu_motion: Motion::settled(0.0),
                focus_scroll_motion: None,
                focus_navigation_repeat: Default::default(),
                last_motion_tick: None,
                wheel_accumulator: 0.0,
                last_wheel_turn: None,
                focus_wheel: focus_wheel::Navigation::default(),
                expanded_toc,
                last_auto_scrolled_toc: None,
                toc_keyboard_row: None,
                last_auto_scrolled_toc_keyboard_row: None,
                focus_actions_visible: false,
                focus_footnotes_visible: false,
                focus_footnote_scroll_delta: 0.0,
                focus_footnote_scroll_positions: HashMap::new(),
                focus_footnote_modifier_tap: egui_view::ModifierTapState::Idle,
            },
            plugin_settings,
            language,
            reading_mode,
            panel: Default::default(),
            configured_layout,

            configured_typesetting,
            focus_style,
            hide_cursor_in_focus_mode,
            cursor_last_pos: None,
            cursor_last_activity: Instant::now(),
            shortcuts,
            sync_settings,
            sync_password,
            canvas_size: None,
            scene_id: NEXT_SCENE_ID.fetch_add(1, Ordering::Relaxed),
            scene_revision: 0,
            page_scenes: HashMap::new(),
            page_scene_lru: VecDeque::new(),
            scroll_section: None,
            scroll_save_due: None,
            progress_writer: Default::default(),
            scroll_viewport: None,
            scroll_target_position,
            scroll_target_source,
            focus_units: Vec::new(),
            focus_units_ready: false,
            classic_footnotes: Vec::new(),
            footnote_loader: footnotes::FootnoteLoader::default(),
            citation_popup_target: None,
            anchor_preview: None,
            active_footnote_reference: None,
            classic_footnote_anchor_y: None,
            classic_footnote_overlay_rect: None,
            focus_unit_index: 0,
            focus_overflow_origin: None,
            focus_selection_anchor: None,
            focus_target_offset: None,
            focus_reflow_anchor: None,
            focus_history: Default::default(),
            focus_anchor: restored_focus_anchor,
            focus_toc_override: None,
            pending_page_turn: None,
            pending_reading_unit_turn: None,
            pending_toc_navigation: None,
            pending_reading_unit_entry: None,
            pending_focus_wheel_turn: None,
            pending_keyboard_scroll_delta: 0.0,
            settings_requested: false,
            feedback_requested: false,
            settings_change_requested: None,
            notice: None,
            notice_timer: TransientMessageTimer::default(),
            error,
            error_timer: TransientMessageTimer::default(),
            source_path,
            reopen_requested: None,
            reopen_font_locator: None,
            reopen_notice: None,
            reopen_error: None,
            exit_requested: false,
        };
        if rebook_app_core::environment::paths().is_some_and(|paths| {
            rebook_app_core::reading::load_book_translation_enabled(paths.data_dir(), &view.book_id)
        }) && view.plugin_settings.translation_endpoint().is_ok()
        {
            view.toggle_translation();
        }
        view
    }
}

fn needs_generated_toc(source: &dyn BookSource) -> bool {
    let entries = &source.book().table_of_contents;
    entries.is_empty()
        || source.table_of_contents_origin() == TableOfContentsOrigin::Fallback
        || (source.table_of_contents_origin() == TableOfContentsOrigin::Embedded
            && embedded_toc_is_page_index(entries))
}

fn embedded_toc_is_page_index(entries: &[rebook_publication::TocEntry]) -> bool {
    fn visit(entries: &[rebook_publication::TocEntry], total: &mut usize, page_labels: &mut usize) {
        for entry in entries {
            *total += 1;
            if toc_label_is_only_a_page_number(&entry.label) {
                *page_labels += 1;
            }
            visit(&entry.children, total, page_labels);
        }
    }

    let mut total = 0;
    let mut page_labels = 0;
    visit(entries, &mut total, &mut page_labels);
    total >= 4 && page_labels * 3 >= total * 2
}

fn toc_label_is_only_a_page_number(label: &str) -> bool {
    let label = label.trim();
    !label.is_empty()
        && label.chars().all(|character| {
            character.is_ascii_digit()
                || ('０'..='９').contains(&character)
                || matches!(
                    character.to_ascii_lowercase(),
                    'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'
                )
        })
}

#[derive(Default)]
pub(super) struct AnnotationDraft {
    note: String,
    focus_pending: bool,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn logical_dimension(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    value.round().clamp(1.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires TORTO_FOOTNOTE_BOOK and TORTO_FOOTNOTE_AUDIT with expected chapter anchors"]
    fn audit_local_book_focus_footnotes() {
        use super::*;
        let book =
            rebook_formats::open_file(std::env::var("TORTO_FOOTNOTE_BOOK").unwrap()).unwrap();
        let source = book.source();
        let expected: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(std::env::var("TORTO_FOOTNOTE_AUDIT").unwrap()).unwrap(),
        )
        .unwrap();
        let mut failures = Vec::new();
        let mut checked_notes = 0;
        let mut checked_references = 0;
        let mut linked = HashMap::new();
        for (index, descriptor) in source.book().sections.iter().enumerate() {
            let section = source.parse_section(index).unwrap();
            let expected_section = expected
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["path"].as_str() == Some(descriptor.href.path()));
            if let Some(expected_section) = expected_section {
                let fragments = expected_section["fragments"].as_array().unwrap();
                for fragment in fragments {
                    checked_notes += 1;
                    let fragment = fragment.as_str().unwrap();
                    let hidden = section
                        .anchors
                        .iter()
                        .find(|anchor| anchor.fragment == fragment)
                        .and_then(|anchor| {
                            section.blocks.iter().find_map(|block| {
                                note_definition_containing_anchor(block, &anchor.source)
                            })
                        })
                        .is_some_and(block_is_footnote_definition);
                    if !hidden {
                        failures.push(format!(
                            "{}#{fragment}: definition remains visible",
                            descriptor.href.path()
                        ));
                    }
                }
                if !fragments.is_empty() {
                    eprintln!(
                        "{}: {} note definitions checked",
                        descriptor.href.path(),
                        fragments.len()
                    );
                }
            }
            for reference in section
                .blocks
                .iter()
                .filter(|block| !block_is_footnote_definition(block))
                .flat_map(block_focus_footnotes)
            {
                if let FocusFootnoteSource::Reference { marker, target, .. } = reference {
                    checked_references += 1;
                    if focus_footnote_text(
                        source.as_ref(),
                        &target,
                        &marker,
                        index,
                        &section,
                        &mut linked,
                    )
                    .is_none()
                    {
                        failures.push(format!(
                            "{}: unresolved footnote {marker} -> {target:?}",
                            descriptor.href.path()
                        ));
                    }
                }
            }
        }
        let expected_total: u64 = expected
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["count"].as_u64().unwrap())
            .sum();
        assert_eq!(
            checked_notes, expected_total,
            "all expected note paragraphs must be covered"
        );
        eprintln!(
            "Audited {} sections, {checked_notes} definitions, {checked_references} references; {} failures",
            source.book().sections.len(),
            failures.len()
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    #[ignore = "requires a local book via TORTO_REFLOW_BOOK"]
    fn inspect_language_game_first_line_reflow() {
        use super::*;
        let book = rebook_formats::open_file(std::env::var("TORTO_REFLOW_BOOK").unwrap()).unwrap();
        let original = book.source();
        let structured = crate::plugins::ParagraphStructureSource::new(original.clone());
        let prefix =
            std::env::var("TORTO_REFLOW_PREFIX").unwrap_or_else(|_| "对达尔文的进化论来说".into());
        let mut found = None;
        for index in 0..original.book().sections.len() {
            let section = original.parse_section(index).unwrap();
            if let Some(block) = section
                .blocks
                .iter()
                .find(|b| block_focus_text(b).starts_with(&prefix))
            {
                found = Some((index, block.clone()));
                break;
            }
        }
        let (index, before) = found.expect("target paragraph");
        let range = block_source_range(&before).unwrap().clone();
        eprintln!("target section={index} node={}", range.start.node);
        structured
            .set_active(
                crate::plugins::ParagraphStructureKey {
                    section_index: index,
                    node: range.start.node.clone(),
                },
                true,
            )
            .unwrap();
        let section = structured.parse_section(index).unwrap();
        let original_section = original.parse_section(index).unwrap();
        let mut style = rebook_layout::ReaderStyle::default();
        style.typography = crate::preferences::load_reader_preferences()
            .unwrap()
            .typography;
        style.typesetting = rebook_layout::ReaderTypesetting::unified();
        style.writing_system = original.book().metadata.writing_system();
        style.focus_footnote_icons = true;
        style.horizontal_margin = 0.0;
        style.spread = rebook_layout::SpreadMode::Scroll;
        let mut engine = rebook_layout::LayoutEngine::with_fonts(
            crate::fonts::embedded_reader_fonts().iter().cloned(),
        );
        for width in [650, 800, 1000] {
            let mut before_baseline = None;
            for (name, blocks) in [
                ("before", &original_section.blocks),
                ("after", &section.blocks),
            ] {
                let layout = engine
                    .layout_blocks(
                        original.as_ref(),
                        blocks,
                        rebook_layout::LayoutViewport::new(width, 10000).unwrap(),
                        &style,
                    )
                    .unwrap();
                for page in &layout.pages {
                    for item in &page.items {
                        if let rebook_layout::PageItem::Text(p) = item {
                            if !p
                                .source
                                .as_ref()
                                .is_some_and(|r| r.start.node == range.start.node)
                            {
                                continue;
                            }
                            let line = p.layout.get(p.lines.start).unwrap();
                            eprintln!(
                                "{width} {name} sentence breaks={}",
                                p.text.matches('\n').count()
                            );
                            if let Some((_, tail)) = p.text.rsplit_once('\n') {
                                eprintln!("last sentence: {tail:?}");
                            }
                            for (index, row) in p.layout.lines().take(3).enumerate() {
                                eprintln!(
                                    "row {width} {name} {index}: {:?} x={} baseline={} height={}",
                                    &p.text[row.text_range()],
                                    row.metrics().offset,
                                    row.metrics().baseline,
                                    row.metrics().line_height
                                );
                                let metrics = row
                                    .runs()
                                    .flat_map(|run| {
                                        run.clusters()
                                            .take(12)
                                            .map(|c| {
                                                (p.text[c.text_range()].to_owned(), c.advance())
                                            })
                                            .collect::<Vec<_>>()
                                    })
                                    .take(12)
                                    .collect::<Vec<_>>();
                                eprintln!("clusters {index}: {metrics:?}");
                            }
                            let list =
                                rebook_renderer::DisplayListCompiler::default().compile(page);
                            let baseline = list.source_text_baseline(&range).unwrap();
                            assert!(
                                (baseline - (p.origin_y + line.metrics().baseline)).abs() < 0.001
                            );
                            if name == "before" {
                                before_baseline = Some(baseline);
                            } else {
                                let previous = before_baseline.unwrap();
                                let corrected =
                                    list.translate_source_text(&range, previous - baseline);
                                assert!(
                                    (corrected.source_text_baseline(&range).unwrap() - previous)
                                        .abs()
                                        < 0.001
                                );
                                for other in &page.items {
                                    if let rebook_layout::PageItem::Text(other) = other
                                        && let Some(other_range) = &other.source
                                        && other_range.start.node != range.start.node
                                    {
                                        assert_eq!(
                                            list.source_rects(std::slice::from_ref(other_range)),
                                            corrected
                                                .source_rects(std::slice::from_ref(other_range))
                                        );
                                    }
                                }
                                let old_offset = previous + 400.0 - 120.0;
                                let screen_y = previous + 400.0 - old_offset;
                                let local_offset = reflow_anchor_offset(
                                    corrected.source_text_baseline(&range).unwrap(),
                                    screen_y,
                                    800.0,
                                    10000.0,
                                );
                                assert!(
                                    (local_offset - old_offset).abs() < 0.001,
                                    "local correction must not scroll preceding paragraphs"
                                );
                                let new_offset =
                                    reflow_anchor_offset(baseline, screen_y, 800.0, 10000.0);
                                let drift = baseline + 400.0 - new_offset - screen_y;
                                assert!(drift.abs() < 0.001);
                                let restored_offset =
                                    reflow_anchor_offset(previous, screen_y, 800.0, 10000.0);
                                assert!((restored_offset - old_offset).abs() < 0.001);
                                eprintln!(
                                    "{width} baseline delta={} corrected screen drift={drift}",
                                    baseline - previous
                                );
                            }
                            eprintln!(
                                "{width} {name} origin=({}, {}) metrics={:?} source_top={:?}",
                                p.origin_x,
                                p.origin_y,
                                line.metrics(),
                                list.source_content_bounds(std::slice::from_ref(&range))
                            );
                            break;
                        }
                    }
                }
            }
        }
    }
    use super::focus_wheel;
    use super::navigation::snapshot_reanchors_focus;
    use super::{
        BookDisplayMetadata, Duration, FOCUS_SCROLL_MAX_DURATION, FOCUS_SCROLL_MIN_DURATION,
        FOCUS_UNIT_MIN_HEIGHT, FocusFootnote, FocusFootnoteSource, FocusNavigationDestination,
        FocusUnit, FollowUp, HashSet, Instant, MOTION_DURATION, Motion, MotionCurve,
        NOTICE_AUTO_DISMISS_DELAY, ReaderOverlay, ReaderUiState, ScrollSectionLayout, SidebarTab,
        SnapshotEffects, TOOLBAR_HIDE_DELAY, TOOLBAR_MOTION_DURATION, TransientMessageTimer,
        TranslationUiState, block_is_footnote_definition,
        embedded_toc_is_page_index, focus_block_paint_ranges,
        focus_footnote_text, focus_footnote_text_in_section,
        focus_footnote_translation_ranges_in_section, focus_list_descendant_root,
        focus_navigation_destination, focus_offset_after_viewport_resize, focus_reading_window,
        focus_scroll_content_height, focus_scroll_duration, focus_scroll_target,
        focus_unit_contains_source_range, focus_unit_geometry_ranges,
        focus_unit_screen_center_y,
        focus_unit_target_offset_for_rect, focus_viewport_height_changed,
        legacy_translated_paragraph_range, logical_dimension, merge_focus_list_descendant,
        merge_inferred_caption_focus_unit, ordered_focus_selection_bounds,
        oversized_focus_unit_scroll_bounds, resolve_book_display_metadata,
        resolved_focus_unit_index, source_range_contains_anchor, table_block_markdown,
        text_block_focus_footnotes, text_block_focus_text, text_block_footnote_references,
    };
    use crate::preferences::ReadingMode;
    use rebook_layout::{
        ImagePlacement, LayoutViewport, PageItem, PageLayout, QuotePlacement, RasterImage,
        SeparatorPlacement,
    };
    use rebook_publication::{
        Block, BlockStyle, Book, BookSource, CaptionPosition, FigureBlock, ImageBlock, ImageStyle,
        Inline, InlineRole, LinkRole, Metadata, NoteBlock, NoteBlockKind, PublicationError,
        PublicationId, PublicationUrl, Resource, Rgba, Section, SectionAnchor, SourceAnchor,
        SourceRange, SpineItem, SpineItemId, TableBlock, TableCell, TableRow, TextBaseline,
        TextBlock, TextBlockKind, TextRun, TextStyle, TocEntry,
    };
    use rebook_reader::{PageDirection, ReaderPosition, ReaderSectionPage};
    use rebook_renderer::DisplayListCompiler;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn toc_entry(label: &str, children: Vec<TocEntry>) -> TocEntry {
        TocEntry {
            label: label.into(),
            href: None,
            children,
        }
    }

    fn staged_title(
        path: &std::path::Path,
        metadata: super::BookDisplayMetadata,
        store: crate::sync::SyncStore,
    ) -> String {
        let mut titles = Vec::new();
        let desktop = super::open_reader_staged(
            path,
            crate::fonts::embedded_reader_fonts(),
            Some(metadata),
            None,
            store,
            LayoutViewport::new(1000, 700).unwrap(),
            None,
            None,
            |_, _, title, _, viewport| {
                titles.push(title);
                Some(viewport)
            },
        )
        .unwrap();
        assert_eq!(titles.len(), 2);
        assert_eq!(
            titles[0], None,
            "navigation should not guess a title from the document URL"
        );
        let final_title = desktop.current_chapter_title().to_owned();
        assert_eq!(
            titles[1].as_deref(),
            Some(final_title.as_str()),
            "the loading shell and visible reader must use the same restored chapter"
        );
        final_title
    }

    #[test]
    fn staged_header_uses_restored_subsection_instead_of_document_title() {
        use std::io::{Cursor, Write};
        let root = std::env::temp_dir().join(format!("torto-title-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("book.epub");
        let package = format!(
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">{}</dc:identifier><dc:title>Book</dc:title></metadata><manifest><item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/></manifest><spine toc="ncx"><itemref idref="chapter"/></spine></package>"#,
            uuid::Uuid::new_v4()
        );
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in [
            ("mimetype", "application/epub+zip"),
            (
                "META-INF/container.xml",
                r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            ("content.opf", package.as_str()),
            (
                "toc.ncx",
                r#"<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><navMap><navPoint id="chapter"><navLabel><text>Chapter</text></navLabel><content src="chapter.xhtml"/><navPoint id="first"><navLabel><text>First subsection</text></navLabel><content src="chapter.xhtml#first"/></navPoint><navPoint id="second"><navLabel><text>Second subsection</text></navLabel><content src="chapter.xhtml#second"/></navPoint></navPoint></navMap></ncx>"#,
            ),
            (
                "chapter.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter</h1><h2 id="first">First subsection</h2><p>First paragraph.</p><h2 id="second">Second subsection</h2><p>Resume paragraph in second subsection.</p></body></html>"#,
            ),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
        let source = rebook_formats::open_file(&path).unwrap().source();
        let section = source.parse_section(0).unwrap();
        let range = section
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::Text(text)
                    if crate::plugins::text_block_text(text).starts_with("Resume paragraph") =>
                {
                    text.source.clone()
                }
                _ => None,
            })
            .unwrap();
        let book_id = source.book().id.as_str().to_owned();
        let mut locator = rebook_publication::LocatorV1::at_start(
            source.book().id.clone(),
            source.book().sections[0].href.clone(),
        );
        assert!(locator.href.fragment().is_none());
        locator.source = Some(range);
        let metadata = super::BookDisplayMetadata {
            id: book_id.clone(),
            title: "Book".into(),
            authors: vec![],
        };
        drop(source);
        let store =
            crate::sync::SyncStore::open_at(root.join("sync.sqlite3"), "title-test").unwrap();
        store.save_progress(&book_id, &locator).unwrap();
        assert_eq!(staged_title(&path, metadata, store), "Second subsection");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires TORTO_TEST_HEADER_BOOK with a local library book"]
    fn local_staged_header_matches_restored_reading_position() {
        let path = std::path::PathBuf::from(std::env::var("TORTO_TEST_HEADER_BOOK").unwrap());
        let library = crate::library::load_default().unwrap();
        let book = library
            .books()
            .iter()
            .find(|book| book.path == path)
            .unwrap();
        let settings = crate::sync::SyncSettings::load_default().unwrap();
        let original_store = crate::sync::SyncStore::open_default(settings.device_id).unwrap();
        let root = std::env::temp_dir().join(format!("torto-local-title-{}", uuid::Uuid::new_v4()));
        let store =
            crate::sync::SyncStore::open_at(root.join("sync.sqlite3"), "title-audit").unwrap();
        if let Some(progress) = original_store.load_progress(&book.id).unwrap() {
            store.save_progress(&book.id, &progress.locator).unwrap();
        }
        let title = staged_title(&path, super::BookDisplayMetadata::from(book), store);
        eprintln!("Local restored header: {title}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn table_caption_focus_copy_and_footnote_ranges_are_complete() {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = rebook_html::parse_section("<html><body><div class='table'><p>Table 1. Values<a href='notes.xhtml#n1' role='doc-noteref'>1</a></p><table><tr><td>42</td></tr></table><p>NOTE: Rounded.</p></div></body></html>", &descriptor, |_| None).unwrap();
        let block = &section.blocks[0];
        let Block::Table(table) = block else { panic!() };
        let ranges = focus_block_paint_ranges(block, table.source.as_ref().unwrap());
        assert_eq!(ranges.len(), 3);
        assert_eq!(super::block_focus_footnotes(block).len(), 1);
        assert!(super::find_block_containing_anchor(block, &ranges[0].start).is_some());
        let markdown = table_block_markdown(table);
        assert_eq!(
            markdown,
            "Table 1. Values1\n\n| 42 |\n| --- |\n\nNOTE: Rounded."
        );
    }

    #[test]
    fn focus_selection_keeps_a_stable_anchor_while_the_endpoint_reverses() {
        assert_eq!(ordered_focus_selection_bounds(4, 7), (4, 7));
        assert_eq!(ordered_focus_selection_bounds(4, 2), (2, 4));
        assert_eq!(ordered_focus_selection_bounds(4, 4), (4, 4));
    }

    struct CountingFootnoteSource {
        book: Book,
        sections: Vec<Section>,
        parse_count: AtomicUsize,
    }

    impl BookSource for CountingFootnoteSource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
            self.parse_count.fetch_add(1, Ordering::Relaxed);
            self.sections
                .get(index)
                .cloned()
                .ok_or_else(|| PublicationError::ResourceNotFound(format!("section {index}")))
        }

        fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
            Err(PublicationError::ResourceNotFound(href.to_string()))
        }
    }

    fn footnote_section(id: &str, path: &str, note: &str) -> Section {
        let id = SpineItemId::new(id).unwrap();
        let href = PublicationUrl::parse(path).unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: id.clone(),
                node: "note".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: id.clone(),
                node: "note".into(),
                text_offset: u64::try_from(note.chars().count()).unwrap(),
            },
        };
        Section {
            id,
            href,
            blocks: vec![Block::Text(TextBlock {
                kind: TextBlockKind::FootnoteDefinition,
                content: vec![Inline::Text(TextRun {
                    text: note.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(source.clone()),
            })],
            anchors: vec![SectionAnchor {
                page_label: None,
                fragment: "note".into(),
                source: source.start,
            }],
        }
    }

    #[test]
    fn endnote_section_is_not_resolved_as_one_giant_note() {
        let descriptor = SpineItem {
            id: SpineItemId::new("notes").unwrap(),
            href: PublicationUrl::parse("notes.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = rebook_html::parse_section_with_hints_and_image_classifier(
            "<html><body><section role='doc-endnotes'><h1>Notes</h1><section><h2>Introduction</h2><ol class='notes'><li class='endnote' id='en1'><p><a href='body.xhtml#r1' role='doc-backlink'>1</a>. First note.</p></li><li class='endnote' id='en2'><p><a href='body.xhtml#r2' role='doc-backlink'>2</a>. Second note.</p><p>Continuation.</p></li></ol></section></section></body></html>",
            &descriptor, |_| None, |_| false, rebook_html::SectionParseHints { note_section: true, ..Default::default() },
        ).unwrap();
        for (id, marker, expected) in [("en1", "1", "First note."), ("en2", "2", "Second note.")] {
            let target = descriptor.href.resolve(&format!("#{id}")).unwrap();
            let text = focus_footnote_text_in_section(&section, &target, marker).unwrap();
            assert!(text.starts_with(expected), "{text}");
            assert!(!text.contains("Introduction"));
            assert!(!text.contains(if id == "en1" {
                "Second note"
            } else {
                "First note"
            }));
            if id == "en2" {
                assert!(text.contains("Continuation."));
            }
            assert_eq!(
                focus_footnote_translation_ranges_in_section(&section, &target).len(),
                if id == "en1" { 1 } else { 2 }
            );
        }
    }

    #[test]
    fn endnote_tables_with_nested_marker_ids_resolve_as_individual_notes() {
        let descriptor = SpineItem {
            id: SpineItemId::new("notes").unwrap(),
            href: PublicationUrl::parse("notes.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: Vec::new(),
        };
        let section = rebook_html::parse_section_with_hints_and_image_classifier(
            r##"<html><body><div><h2>Notes</h2><h3>Introduction</h3><table><tbody><tr><td><p id="n3"><a href="body.xhtml#r3">3</a></p></td><td>The term infantocracy is associated with Milan Kundera.</td></tr></tbody></table><table><tbody><tr><td><p id="n4"><a href="body.xhtml#r4">4</a></p></td><td>Ellis, B. E. White.</td></tr></tbody></table></div></body></html>"##,
            &descriptor,
            |_| None,
            |_| false,
            rebook_html::SectionParseHints { note_section: true, ..Default::default() },
        ).unwrap();
        for (id, marker, expected, excluded) in [
            ("n3", "3", "Milan Kundera", "White"),
            ("n4", "4", "White", "Milan Kundera"),
        ] {
            let target = descriptor.href.resolve(&format!("#{id}")).unwrap();
            let popup = focus_footnote_text_in_section(&section, &target, marker).unwrap();
            assert!(popup.contains(expected), "{popup}");
            assert!(!popup.contains(excluded), "{popup}");
            assert!(!popup.contains("Introduction"), "{popup}");
            assert!(!popup.starts_with(marker), "{popup}");
            assert_eq!(focus_footnote_translation_ranges_in_section(&section, &target).len(), 2);
        }
    }

    #[test]
    #[ignore = "requires TORTO_FOOTNOTE_BOOK pointing to the local Infantilised EPUB"]
    fn local_epub_infantilised_footnotes_resolve_without_neighboring_entries() {
        let path = std::env::var("TORTO_FOOTNOTE_BOOK").unwrap();
        let opened = rebook_formats::open_file_for_reading(path, None).unwrap();
        let source = opened.source();
        for index in 0..source.book().sections.len() {
            let section = source.parse_section(index).unwrap();
            for block in &section.blocks {
                let Block::Text(text) = block else { continue };
                if !rebook_formats::reflow::text(text).starts_with("But while infantilisation") {
                    continue;
                }
                let notes = text_block_focus_footnotes(text);
                assert_eq!(notes.len(), 2);
                for (note, marker, expected, excluded) in [
                    (&notes[0], "3", "Milan Kundera", "Ellis"),
                    (&notes[1], "4", "Ellis", "Milan Kundera"),
                ] {
                    let FocusFootnoteSource::Reference { marker: actual, target, .. } = note
                    else { panic!("not a linked footnote") };
                    assert_eq!(actual, marker);
                    let target_index = source.book().sections.iter()
                        .position(|item| item.href.path() == target.path()).unwrap();
                    let definition = source.parse_section(target_index).unwrap();
                    let popup = focus_footnote_text_in_section(&definition, target, marker).unwrap();
                    assert!(popup.contains(expected), "{popup}");
                    assert!(!popup.contains(excluded), "{popup}");
                    assert!(!popup.starts_with(marker), "{popup}");
                    eprintln!("INFANTILISED_FOOTNOTE marker={marker} popup={popup}");
                }
                return;
            }
        }
        panic!("Infantilised introduction paragraph was not found");
    }

    #[test]
    fn focus_footnotes_reuse_current_and_linked_section_parses() {
        let current = footnote_section("current", "current.xhtml", "1 Current note");
        let linked = footnote_section("linked", "linked.xhtml", "2 Linked note");
        let source = CountingFootnoteSource {
            book: Book {
                id: PublicationId::new("footnote-cache").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: [&current, &linked]
                    .into_iter()
                    .map(|section| SpineItem {
                        id: section.id.clone(),
                        href: section.href.clone(),
                        media_type: "application/xhtml+xml".into(),
                        linear: true,
                        properties: Vec::new(),
                    })
                    .collect(),
                table_of_contents: Vec::new(),
            },
            sections: vec![current.clone(), linked],
            parse_count: AtomicUsize::new(0),
        };
        let mut linked_sections = HashMap::new();

        assert_eq!(
            focus_footnote_text(
                &source,
                &PublicationUrl::parse("current.xhtml#note").unwrap(),
                "1",
                0,
                &current,
                &mut linked_sections,
            )
            .as_deref(),
            Some("Current note")
        );
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 0);

        for _ in 0..2 {
            assert_eq!(
                focus_footnote_text(
                    &source,
                    &PublicationUrl::parse("linked.xhtml#note").unwrap(),
                    "2",
                    0,
                    &current,
                    &mut linked_sections,
                )
                .as_deref(),
                Some("Linked note")
            );
        }
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 1);
        let mut current_unit = current.clone();
        current_unit.blocks.clear();
        current_unit.anchors.clear();
        // A same-file target can live outside the active TOC unit. Prefer the
        // prepared full-section snapshot, then parse only once if uncached.
        linked_sections.insert(0, current.clone());
        for expected_parses in [1, 2] {
            for _ in 0..2 {
                assert_eq!(
                    focus_footnote_text(
                        &source,
                        &PublicationUrl::parse("current.xhtml#note").unwrap(),
                        "1",
                        0,
                        &current_unit,
                        &mut linked_sections,
                    )
                    .as_deref(),
                    Some("Current note")
                );
            }
            assert_eq!(source.parse_count.load(Ordering::Relaxed), expected_parses);
            linked_sections.remove(&0);
        }
    }

    #[test]
    fn chat_footnotes_capture_only_selected_references_and_cached_translation() {
        let mut current = footnote_section("current", "current.xhtml", "Selected paragraph 2 2");
        let Block::Text(paragraph) = &mut current.blocks[0] else {
            unreachable!()
        };
        paragraph.kind = TextBlockKind::Paragraph;
        let range = paragraph.source.clone().unwrap();
        for _ in 0..2 {
            paragraph.content.push(Inline::Text(TextRun {
                text: "2".into(),
                style: TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..TextStyle::default()
                },
                link: Some(PublicationUrl::parse("linked.xhtml#note").unwrap()),
            }));
        }
        let linked = footnote_section("linked", "linked.xhtml", "2 Original note");
        let source = CountingFootnoteSource {
            book: Book {
                id: PublicationId::new("chat-footnotes").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: [&current, &linked]
                    .into_iter()
                    .map(|section| SpineItem {
                        id: section.id.clone(),
                        href: section.href.clone(),
                        media_type: "application/xhtml+xml".into(),
                        linear: true,
                        properties: Vec::new(),
                    })
                    .collect(),
                table_of_contents: Vec::new(),
            },
            sections: vec![current.clone(), linked],
            parse_count: AtomicUsize::new(0),
        };
        let displayed = CountingFootnoteSource {
            book: source.book.clone(),
            sections: vec![
                current,
                footnote_section("linked", "linked.xhtml", "2 译文脚注"),
            ],
            parse_count: AtomicUsize::new(0),
        };
        let snapshot =
            super::chat_footnotes::capture(&source, Some(&displayed), &[range.clone(), range])
                .unwrap()
                .unwrap();
        assert_eq!(snapshot.matches("Original note").count(), 1);
        assert_eq!(snapshot.matches("译文脚注").count(), 1);
        assert_eq!(snapshot.matches("original_marker").count(), 3); // explanation + two references
        assert!(
            super::chat_footnotes::capture(&source, None, &[])
                .unwrap()
                .is_none()
        );
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn multiblock_note_popup_includes_every_continuation_block() {
        let id = SpineItemId::new("notes").unwrap();
        let first_source = SourceRange {
            start: SourceAnchor {
                spine: id.clone(),
                node: "note-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: id.clone(),
                node: "note-1".into(),
                text_offset: 17,
            },
        };
        let continuation_source = SourceRange {
            start: SourceAnchor {
                spine: id.clone(),
                node: "note-1-continuation".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: id.clone(),
                node: "note-1-continuation".into(),
                text_offset: 22,
            },
        };
        let section = Section {
            id: id.clone(),
            href: PublicationUrl::parse("notes.xhtml").unwrap(),
            blocks: vec![Block::Note(NoteBlock {
                kind: NoteBlockKind::Section,
                source: Some(SourceRange {
                    start: first_source.start.clone(),
                    end: continuation_source.end.clone(),
                }),
                blocks: vec![
                    Block::Text(TextBlock {
                        kind: TextBlockKind::FootnoteDefinition,
                        content: vec![Inline::Text(TextRun {
                            text: "1 First paragraph".into(),
                            style: TextStyle::default(),
                            link: None,
                        })],
                        style: BlockStyle::default(),
                        source: Some(first_source.clone()),
                    }),
                    Block::Text(TextBlock {
                        kind: TextBlockKind::FootnoteDefinition,
                        content: vec![Inline::Text(TextRun {
                            text: "Continuation paragraph".into(),
                            style: TextStyle::default(),
                            link: None,
                        })],
                        style: BlockStyle::default(),
                        source: Some(continuation_source.clone()),
                    }),
                ],
            })],
            anchors: vec![SectionAnchor {
                page_label: None,
                fragment: "note-1".into(),
                source: first_source.start.clone(),
            }],
        };

        assert_eq!(
            focus_footnote_text_in_section(
                &section,
                &PublicationUrl::parse("notes.xhtml#note-1").unwrap(),
                "1",
            )
            .as_deref(),
            Some("First paragraph\n\nContinuation paragraph")
        );
        assert_eq!(
            focus_footnote_translation_ranges_in_section(
                &section,
                &PublicationUrl::parse("notes.xhtml#note-1").unwrap(),
            ),
            vec![first_source, continuation_source]
        );
    }

    #[test]
    fn semantic_baseline_footnotes_resolve_and_definitions_are_skipped() {
        let target = PublicationUrl::parse("chapter.xhtml#note-3").unwrap();
        let reference = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "【3】".into(),
                style: TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..TextStyle::default()
                },
                link: Some(target),
            })],
            style: BlockStyle::default(),
            source: None,
        };
        assert_eq!(
            text_block_footnote_references(&reference)
                .into_iter()
                .map(|(marker, _)| marker)
                .collect::<Vec<_>>(),
            ["【3】"]
        );

        let definition = Block::Text(TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "【3】".into(),
                style: TextStyle {
                    link_role: LinkRole::FootnoteBacklink,
                    ..TextStyle::default()
                },
                link: Some(PublicationUrl::parse("chapter.xhtml#ref-3").unwrap()),
            })],
            style: BlockStyle::default(),
            source: None,
        });
        assert!(block_is_footnote_definition(&definition));

        let semantic_definition = Block::Text(TextBlock {
            kind: TextBlockKind::FootnoteDefinition,
            content: vec![Inline::Text(TextRun {
                text: "Definition without an authored backlink".into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: None,
        });
        assert!(block_is_footnote_definition(&semantic_definition));
    }

    #[test]
    #[ignore = "requires TORTO_TEST_NATIVE_GENERATION pointing to the local Pick, Click, Flick! cache"]
    fn local_native_wikipedia_footnote_resolves_to_complete_popup_text() {
        let directory =
            std::path::PathBuf::from(std::env::var("TORTO_TEST_NATIVE_GENERATION").unwrap());
        let manifest: rebook_formats::pdf_reflow::Manifest =
            serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).unwrap())
                .unwrap();
        let source =
            rebook_formats::pdf_reflow::ReflowSource::open(&directory, manifest.book.id.as_str())
                .unwrap();
        for index in 0..source.book().sections.len() {
            let section = source.parse_section(index).unwrap();
            for block in &section.blocks {
                let Block::Text(text) = block else { continue };
                let plain = rebook_formats::reflow::text(text);
                if !plain.starts_with("Wikipedia") || !plain.contains("definition:") {
                    continue;
                }
                let notes = text_block_focus_footnotes(text);
                let [FocusFootnoteSource::Reference { marker, target, .. }] = notes.as_slice()
                else {
                    panic!("missing Wikipedia linked footnote: {plain}");
                };
                assert_eq!(marker, "2");
                let target_index = source
                    .book()
                    .sections
                    .iter()
                    .position(|item| item.href.path() == target.path())
                    .unwrap();
                let definition = source.parse_section(target_index).unwrap();
                let popup = focus_footnote_text_in_section(&definition, target, marker).unwrap();
                let compact = popup.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(
                    popup.contains("en.wikipedia.org/wiki/Interaction_technique"),
                    "{popup}"
                );
                assert!(compact.contains("references to Wikipedia"), "{popup}");
                assert!(compact.contains("original sources that"), "{popup}");
                assert!(popup.contains("change."), "{popup}");
                assert!(!popup.starts_with("2."), "{popup}");
                eprintln!("WIKIPEDIA_FOOTNOTE section={index} target={target} popup={popup}");
                return;
            }
        }
        panic!("Wikipedia definition paragraph was not found");
    }

    #[test]
    fn superscript_backlinks_are_not_exposed_as_focus_footnotes() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun {
                text: "[5]".into(),
                style: TextStyle {
                    baseline: TextBaseline::Superscript,
                    link_role: LinkRole::FootnoteBacklink,
                    ..TextStyle::default()
                },
                link: Some(PublicationUrl::parse("chapter.xhtml#ref-5").unwrap()),
            })],
            style: BlockStyle::default(),
            source: None,
        };

        assert!(text_block_focus_footnotes(&block).is_empty());
    }

    #[test]
    fn mixed_footnotes_and_citations_follow_inline_appearance_order() {
        let source = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "mixed-notes".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "mixed-notes".into(),
                text_offset: 100,
            },
        };
        let citation = |text: &str, number| {
            Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle {
                    inline_citation: number,
                    ..Default::default()
                },
                link: None,
            })
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            style: BlockStyle::default(),
            source: Some(source.clone()),
            content: vec![
                citation("First ", 2),
                citation("citation", 2),
                Inline::Text(TextRun {
                    text: "1".into(),
                    style: TextStyle {
                        link_role: LinkRole::FootnoteReference,
                        ..Default::default()
                    },
                    link: Some(PublicationUrl::parse("notes.xhtml#n1").unwrap()),
                }),
                citation("Second citation", 1),
                Inline::Text(TextRun {
                    text: "Inline note".into(),
                    style: TextStyle {
                        inline_role: InlineRole::Footnote,
                        ..Default::default()
                    },
                    link: None,
                }),
            ],
        };
        let (mut reader, _, _) = super::semantic_layout::tests::fixture();
        let notes = reader.resolve_focus_footnotes(&Block::Text(block));
        assert_eq!(
            notes
                .iter()
                .map(|note| (note.citation.is_some(), note.number))
                .collect::<Vec<_>>(),
            [(true, 2), (false, 1), (true, 1), (false, 2)]
        );
        assert_eq!(notes[0].text, "First citation");
        assert_eq!(notes[2].text, "Second citation");
        assert_eq!(notes[3].text, "Inline note");
        assert_eq!(notes[1].owner, Some(source.clone()));
        assert_eq!(notes[3].owner, Some(source));
    }

    #[test]
    fn inline_footnotes_are_separated_from_focus_prose() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                Inline::Text(TextRun {
                    text: "Body".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
                Inline::Text(TextRun {
                    text: "Inline note".into(),
                    style: TextStyle {
                        inline_role: InlineRole::Footnote,
                        ..TextStyle::default()
                    },
                    link: None,
                }),
                Inline::Text(TextRun {
                    text: " continues.".into(),
                    style: TextStyle::default(),
                    link: None,
                }),
            ],
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(text_block_focus_text(&block), "Body continues.");
        assert!(matches!(
            text_block_focus_footnotes(&block).as_slice(),
            [FocusFootnoteSource::Inline(note, 1)] if note == "Inline note"
        ));
    }

    #[test]
    fn footnote_plain_text_excludes_return_links_and_original_reference_numbers() {
        for backlink in ["*1", "BACK TO NOTE REFERENCE1"] {
            let block = TextBlock { kind: TextBlockKind::FootnoteDefinition,
                content: vec![
                    Inline::Text(TextRun { text: backlink.into(), style: TextStyle {
                        link_role: LinkRole::FootnoteBacklink, ..Default::default()
                    }, link: Some(PublicationUrl::parse("chapter.xhtml#ref1").unwrap()) }),
                    Inline::Text(TextRun { text: "Actual note content.".into(), style: Default::default(), link: None }),
                ], style: Default::default(), source: None };
            assert_eq!(text_block_focus_text(&block), "Actual note content.");
        }
    }

    #[test]
    fn embedded_page_number_bookmarks_require_a_generated_pdf_toc() {
        let mut entries = vec![
            toc_entry("书名", Vec::new()),
            toc_entry("版权", Vec::new()),
            toc_entry("目录", Vec::new()),
        ];
        entries.extend((1..=12).map(|page| toc_entry(&page.to_string(), Vec::new())));

        assert!(embedded_toc_is_page_index(&entries));
        assert!(!embedded_toc_is_page_index(&[
            toc_entry("第一章 书是什么？", Vec::new()),
            toc_entry("第二章 一本书的诞生", Vec::new()),
            toc_entry("第三章 设计方法", Vec::new()),
            toc_entry("附录", Vec::new()),
        ]));
    }

    #[test]
    fn original_pdf_forces_classic_mode_until_ocr_reflow_is_active() {
        use super::{ReadingLayout, SpreadMode};
        let original = ReadingLayout::resolve(true, ReadingMode::Focus, SpreadMode::Double);
        assert_eq!(original.mode, ReadingMode::Classic);
        assert_eq!(original.spread, SpreadMode::Scroll);
        let reflow = ReadingLayout::resolve(false, ReadingMode::Focus, SpreadMode::Double);
        assert_eq!(reflow.mode, ReadingMode::Focus);
        let ordinary = ReadingLayout::resolve(false, ReadingMode::Classic, SpreadMode::Double);
        assert_eq!(ordinary.mode, ReadingMode::Classic);
        assert_eq!(ordinary.spread, SpreadMode::Double);
    }

    #[test]
    fn focus_mode_uses_unified_typesetting_without_overwriting_the_classic_preference() {
        let configured = rebook_layout::ReaderTypesetting::default();
        assert_eq!(configured.mode, rebook_layout::TypesettingMode::Book);

        let mut style = rebook_layout::ReaderStyle::default();
        let mut layout = super::ReadingLayout {
            mode: ReadingMode::Focus,
            spread: super::SpreadMode::Double,
        };
        layout.apply(&mut style, &configured);
        assert_eq!(style.typesetting, rebook_layout::ReaderTypesetting::unified());
        assert_eq!(style.spread, super::SpreadMode::Scroll);
        layout.mode = ReadingMode::Classic;
        layout.apply(&mut style, &configured);
        assert_eq!(style.typesetting, configured);
        assert_eq!(style.spread, super::SpreadMode::Double);
    }

    #[test]
    fn logical_dimension_rejects_invalid_sizes_and_rounds_pixels() {
        assert_eq!(logical_dimension(f64::NAN), 0);
        assert_eq!(logical_dimension(f64::INFINITY), 0);
        assert_eq!(logical_dimension(-1.0), 0);
        assert_eq!(logical_dimension(0.0), 0);
        assert_eq!(logical_dimension(10.4), 10);
        assert_eq!(logical_dimension(10.6), 11);
    }

    #[test]
    fn physical_pdf_scroll_pages_trim_only_the_layout_margins() {
        let spine = SpineItemId::new("page-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "page-image".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "page-image".into(),
                text_offset: 1,
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(400, 500).unwrap(),
            background: Rgba {
                red: 255,
                green: 255,
                blue: 255,
                alpha: 255,
            },
            leading_gap: 0.0,
            items: vec![PageItem::Image(ImagePlacement {
                clip: None,
                formula_presentation: None,
                image: RasterImage {
                    deferred: None,
                    origin: None,
                    blob: None,
                    width: 2,
                    height: 2,
                    pixels: vec![255; 16].into(),
                },
                x: 20.0,
                y: 40.0,
                width: 360.0,
                height: 420.0,
                source: Some(source.clone()),
                text_layer: None,
                replacement: None,
            })],
        };
        let entry = ReaderSectionPage {
            position: ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            page: Arc::new(DisplayListCompiler.compile(&page)),
            placeholder: false,
            visible_top: None,
            visible_bottom: None,
        };

        let layout = ScrollSectionLayout::new(0, 0, vec![entry], true);

        assert!((layout.page_origins[0] - 40.0).abs() < f32::EPSILON);
        assert!((layout.page_heights[0] - 420.0).abs() < f32::EPSILON);
        assert_eq!(layout.page_at_content_y(0.0), Some((0, 40.0)));
        assert_eq!(layout.source_top(&source), Some(0.0));
        assert_eq!(
            layout.pages[0].page.source_range_nearest_y(40.0),
            Some(source)
        );
    }

    #[test]
    fn continuous_layout_restores_an_image_gap_lost_at_a_page_break() {
        let page = |page_index, leading_gap| {
            let layout = PageLayout {
                decorations: Vec::new(),
                viewport: LayoutViewport::new(400, 500).unwrap(),
                background: Rgba::BLACK,
                leading_gap,
                items: vec![PageItem::Image(ImagePlacement {
                    clip: None,
                    formula_presentation: None,
                    image: RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 2,
                        height: 2,
                        pixels: vec![255; 16].into(),
                    },
                    x: 20.0,
                    y: 40.0,
                    width: 360.0,
                    height: 100.0,
                    source: None,
                    text_layer: None,
                    replacement: None,
                })],
            };
            ReaderSectionPage {
                position: ReaderPosition {
                    section_index: 0,
                    segment_index: 0,
                    page_index,
                },
                page: Arc::new(DisplayListCompiler.compile(&layout)),
                placeholder: false,
                visible_top: None,
                visible_bottom: None,
            }
        };
        let layout = ScrollSectionLayout::new(0, 0, vec![page(0, 0.0), page(1, 20.0)], false);
        let first_bottom = layout.content_y(0, 140.0);
        let second_top = layout.content_y(1, 40.0);

        assert!((second_top - first_bottom - 20.0).abs() < f32::EPSILON);
        assert!((layout.page_origins[1] - 40.0).abs() < f32::EPSILON);
        assert!((layout.page_heights[0] - 160.0).abs() < f32::EPSILON);

        // A logical subsection crossing storage chunks is cropped at each
        // chunk edge, so neither a blank page tail nor a new page head remains.
        let mut owner = page(0, 0.0);
        owner.position.section_index = 19;
        owner.visible_top = Some(40.0);
        owner.visible_bottom = Some(140.0);
        let mut continuation = page(0, 20.0);
        continuation.position.section_index = 20;
        continuation.visible_top = Some(40.0);
        continuation.visible_bottom = Some(140.0);
        let layout = ScrollSectionLayout::new(19, 0, vec![owner, continuation], false);
        assert!((layout.page_tops[1] - 100.0).abs() < f32::EPSILON);
        assert!((layout.content_height - 200.0).abs() < f32::EPSILON);
        assert_eq!(layout.page_at_content_y(100.0), Some((1, 40.0)));
    }

    #[test]
    fn continuous_layout_bridges_quote_accents_across_preserved_page_gaps() {
        let spine = SpineItemId::new("chapter").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "poem".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "poem".into(),
                text_offset: 100,
            },
        };
        let page = |page_index, leading_gap, continued_before, continued_after| {
            let layout = PageLayout {
                decorations: Vec::new(),
                viewport: LayoutViewport::new(400, 200).unwrap(),
                background: Rgba::BLACK,
                leading_gap,
                items: vec![
                    PageItem::Quote(QuotePlacement {
                        x: 20.0,
                        y: 10.0,
                        width: 360.0,
                        height: 180.0,
                        continued_before,
                        continued_after,
                        fill: Rgba {
                            alpha: 0,
                            ..Rgba::BLACK
                        },
                        accent: Rgba::BLACK,
                        sources: vec![source.clone()],
                    }),
                    PageItem::Separator(SeparatorPlacement {
                        decoration: None, height: 1.,
                        x: 40.0,
                        y: 50.0,
                        width: 80.0,
                    }),
                ],
            };
            ReaderSectionPage {
                position: ReaderPosition {
                    section_index: 0,
                    segment_index: 0,
                    page_index,
                },
                page: Arc::new(DisplayListCompiler.compile(&layout)),
                placeholder: false,
                visible_top: None,
                visible_bottom: None,
            }
        };
        let layout = ScrollSectionLayout::new(
            0,
            0,
            vec![page(0, 0.0, false, true), page(1, 20.0, true, false)],
            false,
        );

        let [bridge] = layout.quote_bridges.as_slice() else {
            panic!("matching quote continuations should bridge their preserved page gap");
        };
        assert!((bridge.top - 51.0).abs() < f32::EPSILON);
        assert!((bridge.bottom - 71.0).abs() < f32::EPSILON);
        assert!((bridge.style.x - 26.0).abs() < f32::EPSILON);
        assert!((bridge.style.width - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    fn highlight_checks_persist_repairs_and_recheck_changed_sources() {
        use crate::highlights::HighlightRepository;
        let mut section = footnote_section("chapter", "chapter.xhtml", &"a".repeat(224));
        let Block::Text(text) = &mut section.blocks[0] else {
            unreachable!()
        };
        text.kind = TextBlockKind::Paragraph;
        let canonical = text.source.clone().unwrap();
        let source = CountingFootnoteSource {
            book: Book {
                id: PublicationId::new("range-checks").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![SpineItem {
                    id: section.id.clone(),
                    href: section.href.clone(),
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: Vec::new(),
            },
            sections: vec![section],
            parse_count: AtomicUsize::new(0),
        };
        let path = std::env::temp_dir().join(format!(
            "torto-range-checks-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        let repository = crate::sync::SyncStore::open_at(path.clone(), "device").unwrap();
        let mut store = crate::highlights::HighlightStore::from_repository(repository.clone());
        let mut legacy = canonical.clone();
        legacy.end.text_offset = 69;
        let highlight = crate::highlights::StoredHighlight::with_note(
            "range-checks".into(),
            vec![legacy.clone()],
            "译".repeat(69),
            Some("keep this note".into()),
        );
        store.insert(&highlight).unwrap();
        for _ in 0..8 {
            let additional = crate::highlights::StoredHighlight::with_note(
                "range-checks".into(), vec![legacy.clone()], "译".repeat(69), None,
            );
            store.insert(&additional).unwrap();
        }
        let mut highlights = store.for_book("range-checks");
        super::repair_legacy_translated_paragraph_highlights(
            &source,
            &mut highlights,
            &mut store,
            Some("v1"),
        );
        assert_eq!(highlights[0].ranges, vec![canonical.clone()]);
        assert_eq!(store.for_book("range-checks")[0], highlights[0]);
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 1);
        super::repair_legacy_translated_paragraph_highlights(
            &source,
            &mut highlights,
            &mut store,
            Some("v1"),
        );
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 1);
        super::repair_legacy_translated_paragraph_highlights(
            &source,
            &mut highlights,
            &mut store,
            Some("v2"),
        );
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 2);
        assert!(repository.repair_ranges(&highlights[0], &[legacy]).unwrap());
        highlights = store.for_book("range-checks");
        super::repair_legacy_translated_paragraph_highlights(
            &source,
            &mut highlights,
            &mut store,
            Some("v2"),
        );
        assert_eq!(source.parse_count.load(Ordering::Relaxed), 3);
        assert_eq!(highlights[0].ranges, vec![canonical]);
        drop((store, repository));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn indexed_focus_geometry_matches_full_page_scan_for_compound_blocks() {
        let (base, _, _) = super::semantic_layout::tests::fixture();
        let html = format!(
            "<html><body><h1>Heading</h1><p>{}</p><blockquote><p>Quoted text.</p></blockquote><table><tr><td>Cell one.</td><td>Cell two.</td></tr></table><ul><li>First item.</li><li>Second item.</li></ul></body></html>",
            "Long paragraph across pages. ".repeat(300)
        );
        let section =
            rebook_html::parse_section(&html, &base.source.book().sections[0], |_| None).unwrap();
        let (mut reader, _, _) =
            super::semantic_layout::tests::fixture_with_blocks(section.blocks.clone());
        let layout = reader.current_scroll_layout().unwrap();
        assert!(layout.pages.len() > 1);
        for block in &section.blocks {
            let Some(range) = super::block_source_range(block) else {
                continue;
            };
            let ranges = super::focus_block_paint_ranges(block, range);
            let actual = super::focus_unit_geometry(&layout, &ranges);
            let mut bounds: Option<egui::Rect> = None;
            let mut position = None;
            for (index, page) in layout.pages.iter().enumerate() {
                for rect in page
                    .page
                    .source_content_bounds(&ranges)
                    .into_iter()
                {
                    let rect = egui::Rect::from_min_max(
                        egui::pos2(rect.x0 as f32, layout.content_y(index, rect.y0 as f32)),
                        egui::pos2(rect.x1 as f32, layout.content_y(index, rect.y1 as f32)),
                    );
                    bounds = Some(bounds.map_or(rect, |current| current.union(rect)));
                    position.get_or_insert(page.position);
                }
            }
            assert_eq!(actual, bounds.zip(position), "{range:?}");
        }
        let reused = reader.current_scroll_layout().unwrap();
        assert!(Arc::ptr_eq(&layout, &reused));
        reader.invalidate_page_scenes();
        assert!(!Arc::ptr_eq(
            &layout,
            &reader.current_scroll_layout().unwrap()
        ));
    }

    #[test]
    fn legacy_full_paragraph_translation_range_expands_to_the_canonical_source() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let canonical = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 224,
            },
        };
        let legacy = SourceRange {
            start: canonical.start.clone(),
            end: SourceAnchor {
                spine,
                node: "paragraph-1".into(),
                text_offset: 69,
            },
        };
        let blocks = vec![Block::Text(TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![rebook_publication::Inline::Text(
                rebook_publication::TextRun {
                    text: "a".repeat(224),
                    style: rebook_publication::TextStyle::default(),
                    link: None,
                },
            )],
            style: BlockStyle::default(),
            source: Some(canonical.clone()),
        })];
        let translated_quote = "译".repeat(69);

        assert_eq!(
            legacy_translated_paragraph_range(&blocks, &legacy, &translated_quote),
            Some(canonical)
        );
        assert_eq!(
            legacy_translated_paragraph_range(&blocks, &legacy, &"a".repeat(69)),
            None
        );
    }

    #[test]
    fn focus_unit_anchor_matching_uses_half_open_source_ranges() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 4,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 12,
            },
        };
        let at_start = SourceAnchor {
            spine: spine.clone(),
            node: "paragraph-1".into(),
            text_offset: 4,
        };
        let at_end = SourceAnchor {
            spine,
            node: "paragraph-1".into(),
            text_offset: 12,
        };

        assert!(source_range_contains_anchor(&range, &at_start));
        assert!(!source_range_contains_anchor(&range, &at_end));
    }

    #[test]
    fn table_focus_unit_uses_cell_ranges_for_layout_and_highlighting() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 8,
            },
        };
        let table_range = range("table");
        let first_cell = range("cell-1");
        let second_cell = range("cell-2");
        let cell = |source| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: Vec::new(),
                style: BlockStyle::default(),
                source: Some(source),
            },
            authored_alignment: None,
            column_span: 1,
            row_span: 1,
            header: false,
        };
        let block = Block::Table(TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            rows: vec![TableRow {
                cells: vec![cell(first_cell.clone()), cell(second_cell.clone())],
            }],
            source: Some(table_range.clone()),
        });

        assert_eq!(
            focus_block_paint_ranges(&block, &table_range),
            vec![first_cell, second_cell]
        );
    }

    #[test]
    fn quote_structure_actions_target_body_sources_only() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let text = |kind, node: &str| TextBlock {
            kind,
            content: Vec::new(),
            style: BlockStyle::default(),
            source: Some(SourceRange {
                start: SourceAnchor {
                    spine: spine.clone(),
                    node: node.into(),
                    text_offset: 0,
                },
                end: SourceAnchor {
                    spine: spine.clone(),
                    node: node.into(),
                    text_offset: 8,
                },
            }),
        };
        let first = text(TextBlockKind::Blockquote, "quote-first");
        let second = text(TextBlockKind::Paragraph, "quote-second");
        let expected = vec![
            first.source.clone().unwrap(),
            second.source.clone().unwrap(),
        ];
        let quote = Block::Quote(rebook_publication::QuoteBlock {
            body: vec![first.clone(), second],
            attribution: Some(text(TextBlockKind::QuoteAttribution, "credit")),
            source: None,
        });
        assert_eq!(super::focus_block_structure_ranges(&quote), expected);
        assert_eq!(
            super::focus_block_structure_ranges(&Block::Text(first)),
            expected[..1]
        );
    }

    #[test]
    fn figure_focus_unit_paints_both_images_and_captions() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 8,
            },
        };
        let figure_range = range("figure");
        let image_range = range("image");
        let caption_range = range("caption");
        let block = Block::Figure(FigureBlock {
            body: Vec::new(),
            images: vec![ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                href: PublicationUrl::parse("image.png").unwrap(),
                alt: String::new(),
                style: ImageStyle::default(),
                source: Some(image_range.clone()),
                text_layer: None,
            }],
            captions: vec![TextBlock {
                kind: TextBlockKind::Caption,
                content: Vec::new(),
                style: BlockStyle::default(),
                source: Some(caption_range.clone()),
            }],
            caption_position: CaptionPosition::After,
            style: BlockStyle::default(),
            source: Some(figure_range.clone()),
        });

        assert_eq!(
            focus_block_paint_ranges(&block, &figure_range),
            vec![image_range, caption_range]
        );
    }

    #[test]
    fn inferred_caption_merges_into_the_image_focus_unit() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str, length: u64| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: length,
            },
        };
        let image_range = range("image", 0);
        let caption_range = range("caption", 18);
        let mut image = FocusUnit {
            media_block: None,
            media_key: None,
            list_group: None,
            range: image_range.clone(),
            paint_ranges: vec![image_range],
            structure_ranges: Vec::new(),
            text: "Image".into(),
            clipboard_text: "Image".into(),
            position: ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            rect: egui::Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(90.0, 80.0)),
            is_image: true,
            image_rect: None,
            caption_rect: None,
            heading_rect: None,
            is_table: false,
            rectangular_activation: false,
            structured_activation: false,
            rectangular_activation_rect: None,
            footnotes: Vec::new(),
        };
        let caption = FocusUnit {
            media_block: None,
            media_key: None,
            list_group: None,
            range: caption_range.clone(),
            paint_ranges: vec![caption_range.clone()],
            structure_ranges: vec![caption_range.clone()],
            text: "Figure 1. A leaf.".into(),
            clipboard_text: "Figure 1. A leaf.".into(),
            position: image.position,
            rect: egui::Rect::from_min_max(egui::pos2(10.0, 84.0), egui::pos2(90.0, 104.0)),
            is_image: false,
            image_rect: None,
            caption_rect: None,
            heading_rect: None,
            is_table: false,
            rectangular_activation: false,
            structured_activation: false,
            rectangular_activation_rect: None,
            footnotes: vec![FocusFootnote {
                owner: None,
                stable_id: None,
                citation: None,
                number: 1,
                text: "Caption note".into(),
            }],
        };

        let image_only_rect = image.rect;
        image.image_rect = Some(image_only_rect);
        merge_inferred_caption_focus_unit(&mut image, caption);

        assert_eq!(image.range.end, caption_range.end);
        assert_eq!(image.structure_ranges, [caption_range.clone()]);
        assert_eq!(image.paint_ranges.len(), 2);
        assert_eq!(image.text, "Figure 1. A leaf.");
        assert_eq!(image.clipboard_text, "Figure 1. A leaf.");
        assert_eq!(image.rect.max.y, 104.0);
        assert_eq!(image.image_rect, Some(image_only_rect));
        assert_eq!(image.caption_rect.unwrap().min.y, 84.0);
        assert!(image.is_image);
        assert_eq!(image.footnotes[0].text, "Caption note");
    }

    fn image_caption_fixture(image: egui::Rect, full: egui::Rect) -> FocusUnit {
        let anchor = SourceAnchor {
            spine: SpineItemId::new("image-chapter").unwrap(),
            node: "image".into(),
            text_offset: 0,
        };
        FocusUnit {
            media_block: None,
            media_key: None,
            list_group: None,
            range: SourceRange {
                start: anchor.clone(),
                end: anchor,
            },
            paint_ranges: Vec::new(),
            structure_ranges: Vec::new(),
            text: "Caption".into(),
            clipboard_text: "Caption".into(),
            position: ReaderPosition {
                section_index: 0,
                segment_index: 0,
                page_index: 0,
            },
            rect: full,
            is_image: true,
            image_rect: Some(image),
            caption_rect: None,
            heading_rect: None,
            is_table: false,
            rectangular_activation: false,
            structured_activation: false,
            rectangular_activation_rect: None,
            footnotes: Vec::new(),
        }
    }

    #[test]
    fn fitting_image_with_long_caption_starts_centered_then_scrolls_to_caption_end() {
        let rect =
            |top, bottom| egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(400.0, bottom));
        let unit = image_caption_fixture(rect(1000.0, 1600.0), rect(1000.0, 2000.0));
        let (start, end) = super::image_caption_scroll_bounds(&unit, 800.0).unwrap();
        assert_eq!(start, 1300.0);
        assert_eq!(unit.target_offset(800.0), start);
        assert_eq!(unit.image_rect.unwrap().center().y + 400.0 - start, 400.0);
        assert_eq!(end, 1880.0);
        let mut offset = start;
        let mut stops = vec![offset];
        while let Some(next) =
            super::focus_scroll_target(offset, start, end, 240.0, PageDirection::Next)
        {
            assert!(next > offset && next - offset <= 240.01);
            offset = next;
            stops.push(offset);
            assert!(stops.len() < 10);
        }
        assert!((offset - end).abs() < 0.01);
        for expected in stops.iter().rev().skip(1) {
            offset = super::focus_scroll_target(offset, start, end, 240.0, PageDirection::Previous)
                .unwrap();
            assert!((offset - expected).abs() < 0.01);
        }
        assert!(
            super::focus_scroll_target(offset, start, end, 240.0, PageDirection::Previous)
                .is_none()
        );
        // No virtual minimum-height box for a small image followed by long text.
        let small = image_caption_fixture(rect(1000.0, 1100.0), rect(1000.0, 2000.0));
        assert_eq!(small.target_offset(800.0), 1050.0);
    }

    #[test]
    fn single_screen_caption_is_a_centered_navigation_stop() {
        let rect =
            |top, bottom| egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(400.0, bottom));
        let mut unit = image_caption_fixture(rect(1000.0, 1600.0), rect(1000.0, 2000.0));
        unit.caption_rect = Some(rect(1620.0, 2000.0));
        let (start, end) = super::image_caption_scroll_bounds(&unit, 800.0).unwrap();
        assert_eq!((start, end), (1300.0, 1810.0));
        assert_eq!(
            unit.navigation_target(start, 800.0, start, end, PageDirection::Next),
            Some(end)
        );
        assert_eq!(
            unit.navigation_target(end, 800.0, start, end, PageDirection::Previous),
            Some(start)
        );
        assert!(
            unit.navigation_target(end, 800.0, start, end, PageDirection::Next)
                .is_none()
        );
        assert!(
            unit.navigation_target(start, 800.0, start, end, PageDirection::Previous)
                .is_none()
        );
        assert_eq!(unit.caption_rect.unwrap().center().y + 400.0 - end, 400.0);

        unit.image_rect = Some(rect(1000.0, 2200.0));
        unit.caption_rect = Some(rect(2220.0, 2820.0));
        unit.rect = rect(1000.0, 2820.0);
        let (start, end) = super::image_caption_scroll_bounds(&unit, 800.0).unwrap();
        assert_eq!((start, end), (1120.0, 2520.0));
        let mut current = start;
        let mut stops = vec![current];
        while let Some(next) =
            unit.navigation_target(current, 800.0, start, end, PageDirection::Next)
        {
            assert!(next > current);
            stops.push(next);
            current = next;
            assert!(stops.len() < 20);
        }
        assert_eq!(stops, vec![1120.0, 1360.0, 1600.0, 1840.0, 2080.0, 2520.0]);
        for expected in stops.iter().rev().skip(1) {
            current = unit
                .navigation_target(current, 800.0, start, end, PageDirection::Previous)
                .unwrap();
            assert_eq!(current, *expected);
        }
        // A caption longer than a screen must keep intermediate reading stops.
        unit.image_rect = Some(rect(1000.0, 1600.0));
        unit.caption_rect = Some(rect(1620.0, 2600.0));
        unit.rect = rect(1000.0, 2600.0);
        let (start, end) = super::image_caption_scroll_bounds(&unit, 800.0).unwrap();
        assert!(
            unit.navigation_target(start, 800.0, start, end, PageDirection::Next)
                .unwrap()
                < end
        );
    }

    #[test]
    fn image_caption_entry_respects_reading_order_and_viewport_changes() {
        let rect =
            |top, bottom| egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(400.0, bottom));
        for unit in [
            image_caption_fixture(rect(1000.0, 1600.0), rect(1000.0, 1750.0)), // all fits
            image_caption_fixture(rect(1000.0, 1900.0), rect(1000.0, 2200.0)), // tall image
            image_caption_fixture(rect(1400.0, 2000.0), rect(1000.0, 2000.0)), // caption before
        ] {
            assert!(super::image_caption_scroll_bounds(&unit, 800.0).is_none());
            assert_eq!(
                unit.target_offset(800.0),
                focus_unit_target_offset_for_rect(unit.rect, 800.0)
            );
        }
        let mut unit = image_caption_fixture(rect(1000.0, 1600.0), rect(1000.0, 2000.0));
        assert_eq!(unit.offset_after_resize(800.0, 700.0, 1300.0), 1300.0);
        assert_eq!(unit.offset_after_resize(800.0, 700.0, 1600.0), 1550.0);
        assert_eq!(
            unit.offset_after_resize(700.0, 1200.0, 1550.0),
            unit.target_offset(1200.0)
        );
        assert_eq!(unit.image_progress_offset(800.0, 0.0), 1300.0);
        assert_eq!(unit.image_progress_offset(800.0, 0.5), 1590.0);
        unit.rect.max.y = 2400.0; // narrower layout makes the caption longer
        assert_eq!(unit.image_progress_offset(800.0, 0.5), 1790.0);
        unit.image_rect = None; // multi-image groups deliberately have no single-image anchor
        assert!(super::image_caption_scroll_bounds(&unit, 800.0).is_none());
    }

    #[test]
    fn authored_table_copies_as_markdown_with_escaped_multiline_cells() {
        let cell = |text: &str, header: bool| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: None,
            },
            authored_alignment: None,
            column_span: 1,
            row_span: 1,
            header,
        };
        let table = TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            rows: vec![
                TableRow {
                    cells: vec![cell("Name", true), cell("Value", true)],
                },
                TableRow {
                    cells: vec![
                        cell("A | B", false),
                        cell("first\nsecond; p = \\frac{1}{2}", false),
                    ],
                },
            ],
            source: None,
        };

        assert_eq!(
            table_block_markdown(&table),
            "| Name | Value |\n| --- | --- |\n| A \\| B | first<br>second; p = \\frac{1}{2} |"
        );
    }

    #[test]
    fn markdown_table_uses_the_first_data_row_as_header_and_flattens_cell_spans() {
        let cell = |text: &str, column_span: u16, row_span: u16| TableCell {
            text: TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: None,
            },
            authored_alignment: None,
            column_span,
            row_span,
            header: false,
        };
        let table = TableBlock {
            visualization: None,
            before: Vec::new(),
            after: Vec::new(),
            rows: vec![
                TableRow {
                    cells: vec![cell("Merged", 2, 2), cell("R1", 1, 1)],
                },
                TableRow {
                    cells: vec![cell("R2", 1, 1)],
                },
            ],
            source: None,
        };

        assert_eq!(
            table_block_markdown(&table),
            "| Merged |  | R1 |\n| --- | --- | --- |\n|  |  | R2 |"
        );
    }

    #[test]
    fn first_focus_unit_geometry_includes_leading_headings_without_highlighting_them() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 8,
            },
        };
        let heading = range("heading");
        let table_cell = range("cell");

        assert_eq!(
            focus_unit_geometry_ranges(
                true,
                std::slice::from_ref(&heading),
                std::slice::from_ref(&table_cell),
            ),
            vec![heading, table_cell.clone()]
        );
        assert_eq!(
            focus_unit_geometry_ranges(
                false,
                std::slice::from_ref(&range("later-heading")),
                std::slice::from_ref(&table_cell),
            ),
            vec![table_cell]
        );
    }

    #[test]
    fn nested_list_descendants_merge_into_the_nearest_visible_root_unit() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 8,
            },
        };
        let position = ReaderPosition {
            section_index: 0,
            segment_index: 0,
            page_index: 0,
        };
        let unit = |node: &str, text: &str, y: f32| FocusUnit {
            media_block: None,
            media_key: None,
            list_group: None,
            range: range(node),
            paint_ranges: vec![range(node)],
            structure_ranges: Vec::new(),
            text: text.into(),
            clipboard_text: text.into(),
            position,
            rect: egui::Rect::from_min_size(egui::pos2(20.0, y), egui::vec2(400.0, 40.0)),
            is_image: false,
            image_rect: None,
            caption_rect: None,
            heading_rect: None,
            is_table: false,
            rectangular_activation: false,
            structured_activation: false,
            rectangular_activation_rect: None,
            footnotes: Vec::new(),
        };

        assert_eq!(focus_list_descendant_root(Some((0, 0)), 1), Some(0));
        assert_eq!(focus_list_descendant_root(Some((0, 0)), 2), Some(0));
        assert_eq!(focus_list_descendant_root(Some((0, 0)), 0), None);
        assert_eq!(focus_list_descendant_root(Some((0, 1)), 1), None);

        let mut root = unit("root", "语音与写作：文化转型", 100.0);
        let child_range = range("child");
        let mut child = unit("child", "口头文化与书面文化", 160.0);
        child.footnotes.push(FocusFootnote {
            owner: None,
            stable_id: None,
            citation: None,
            number: 1,
            text: "列表子项脚注".into(),
        });
        merge_focus_list_descendant(&mut root, child);
        merge_focus_list_descendant(&mut root, unit("grandchild", "从学术辩论到书面考试", 220.0));

        assert_eq!(root.paint_ranges.len(), 3);
        assert_eq!(root.range.start.node, "root");
        assert_eq!(root.range.end.node, "grandchild");
        assert_eq!(
            root.text,
            "语音与写作：文化转型\n口头文化与书面文化\n从学术辩论到书面考试"
        );
        assert_eq!(root.rect.top(), 100.0);
        assert_eq!(root.rect.bottom(), 260.0);
        assert_eq!(root.footnotes.len(), 1);
        assert_eq!(root.footnotes[0].text, "列表子项脚注");
        assert!(focus_unit_contains_source_range(&root, &child_range));
    }

    #[test]
    fn heading_toc_anchor_selects_the_first_readable_unit_after_it() {
        let spine = SpineItemId::new("chapter-1").unwrap();
        let range = |node: &str| SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: node.into(),
                text_offset: 8,
            },
        };
        let current = ReaderPosition {
            section_index: 0,
            segment_index: 0,
            page_index: 0,
        };
        let units = ["previous", "target"].map(|node| FocusUnit {
            media_block: None,
            media_key: None,
            list_group: None,
            range: range(node),
            paint_ranges: vec![range(node)],
            structure_ranges: Vec::new(),
            text: node.into(),
            clipboard_text: node.into(),
            position: current,
            rect: egui::Rect::ZERO,
            is_image: false,
            image_rect: None,
            caption_rect: None,
            heading_rect: None,
            is_table: false,
            rectangular_activation: false,
            structured_activation: false,
            rectangular_activation_rect: None,
            footnotes: Vec::new(),
        });
        let heading_anchor = SourceAnchor {
            spine,
            node: "heading".into(),
            text_offset: 0,
        };

        assert_eq!(
            resolved_focus_unit_index(&units, Some(&heading_anchor), Some(1), current),
            1
        );
    }

    #[test]
    fn focus_navigation_empty_section_uses_the_adjacent_section() {
        assert_eq!(
            focus_navigation_destination(0, 0, PageDirection::Previous),
            FocusNavigationDestination::AdjacentSection
        );
        assert_eq!(
            focus_navigation_destination(0, 0, PageDirection::Next),
            FocusNavigationDestination::AdjacentSection
        );
    }

    #[test]
    fn focus_navigation_moves_within_units_and_crosses_their_boundaries() {
        assert_eq!(
            focus_navigation_destination(3, 0, PageDirection::Previous),
            FocusNavigationDestination::AdjacentSection
        );
        assert_eq!(
            focus_navigation_destination(3, 0, PageDirection::Next),
            FocusNavigationDestination::Unit(1)
        );
        assert_eq!(
            focus_navigation_destination(3, 2, PageDirection::Previous),
            FocusNavigationDestination::Unit(1)
        );
        assert_eq!(
            focus_navigation_destination(3, 2, PageDirection::Next),
            FocusNavigationDestination::AdjacentSection
        );
    }

    #[test]
    fn focus_anchor_survives_async_content_and_viewport_refreshes() {
        assert!(!snapshot_reanchors_focus(
            SnapshotEffects::static_content_change()
        ));
        assert!(!snapshot_reanchors_focus(SnapshotEffects::viewport_change()));
        assert!(snapshot_reanchors_focus(SnapshotEffects::navigation()));
    }

    #[test]
    fn focus_reading_window_is_centered_and_uses_the_virtual_container_height() {
        let (top, bottom) = focus_reading_window(800.0);

        assert!((top - 280.0).abs() < f32::EPSILON);
        assert!((bottom - 520.0).abs() < f32::EPSILON);
        assert!((bottom - top - FOCUS_UNIT_MIN_HEIGHT).abs() < f32::EPSILON);
    }

    #[test]
    fn reflowed_short_block_scrolls_until_its_tail_enters_reading_window() {
        // 600px block starts at y=500 in an 800px viewport after expanding.
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 100.0), egui::vec2(400.0, 600.0));
        let (top, bottom) =
            super::focus_navigation_scroll_bounds(rect, 800.0, 400.0, 0.0, None).unwrap();
        assert!((top - 0.0).abs() < 0.01);
        let mut offset = 0.0;
        let mut steps = 0;
        while let Some(next) = focus_scroll_target(offset, top, bottom, 240.0, PageDirection::Next)
        {
            assert!(next > offset);
            assert!(next - offset <= 240.01);
            offset = next;
            steps += 1;
            assert!(steps < 10);
            assert_eq!(
                super::focus_navigation_scroll_bounds(rect, 800.0, 400.0, offset, Some(0.0)),
                Some((top, bottom))
            );
        }
        let (_, window_bottom) = focus_reading_window(800.0);
        assert!((rect.bottom() + 400.0 - offset - window_bottom).abs() < 0.01);
        assert!(steps > 1);
        assert!(focus_scroll_target(offset, top, bottom, 240.0, PageDirection::Previous).is_some());
    }

    #[test]
    fn visible_short_blocks_do_not_enter_overflow_navigation() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 600.0));
        assert!(super::focus_navigation_scroll_bounds(rect, 800.0, 400.0, 300.0, None).is_none());
        // A narrower/shorter viewport reclassifies using its current geometry.
        assert!(super::focus_navigation_scroll_bounds(rect, 500.0, 250.0, 300.0, None).is_some());
        assert!(super::focus_navigation_scroll_bounds(rect, 1200.0, 600.0, 300.0, None).is_none());
    }

    #[test]
    fn short_block_clipped_above_can_scroll_back_to_its_start() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 600.0));
        let (top, bottom) =
            super::focus_navigation_scroll_bounds(rect, 800.0, 400.0, 500.0, None).unwrap();
        let next = focus_scroll_target(500.0, top, bottom, 240.0, PageDirection::Previous).unwrap();
        assert!(next < 500.0);
        assert!(focus_scroll_target(500.0, top, bottom, 240.0, PageDirection::Next).is_none());
    }

    #[test]
    fn oversized_focus_units_align_their_top_and_bottom_to_the_reading_window() {
        let table =
            egui::Rect::from_min_size(egui::pos2(20.0, 500.0), egui::vec2(1_200.0, 2_400.0));
        let viewport_height = 800.0;
        let padding = viewport_height * 0.5;

        let (top, bottom) =
            oversized_focus_unit_scroll_bounds(table, viewport_height, padding).unwrap();

        assert!(
            (focus_unit_target_offset_for_rect(table, viewport_height) - top).abs() < f32::EPSILON
        );
        assert!((top - 620.0).abs() < f32::EPSILON);
        assert!((bottom - 2_780.0).abs() < f32::EPSILON);
    }

    #[test]
    fn pixel_rounded_scroll_endpoints_do_not_create_tiny_extra_steps() {
        for (top, bottom) in [(1000.375_f32, 1455.751), (20000.3, 20712.41)] {
            for scale in [1.0_f32, 1.25, 1.5, 2.0] {
                assert!(
                    focus_scroll_target(
                        (bottom * scale).round() / scale,
                        top,
                        bottom,
                        240.0,
                        PageDirection::Next
                    )
                    .is_none()
                );
                assert!(
                    focus_scroll_target(
                        (top * scale).round() / scale,
                        top,
                        bottom,
                        240.0,
                        PageDirection::Previous
                    )
                    .is_none()
                );
                let target =
                    focus_scroll_target(bottom - 100.0, top, bottom, 240.0, PageDirection::Next)
                        .unwrap();
                assert_eq!(target, bottom);
            }
        }
    }

    #[test]
    fn tall_focus_unit_scrolls_by_one_reading_window_and_clamps_at_its_edges() {
        let top = 620.0;
        let bottom = 2_780.0;
        let step = FOCUS_UNIT_MIN_HEIGHT;

        assert_eq!(
            focus_scroll_target(top, top, bottom, step, PageDirection::Next),
            Some(860.0)
        );
        assert_eq!(
            focus_scroll_target(2_700.0, top, bottom, step, PageDirection::Next),
            Some(bottom)
        );
        assert_eq!(
            focus_scroll_target(bottom, top, bottom, step, PageDirection::Next),
            None
        );
        assert_eq!(
            focus_scroll_target(700.0, top, bottom, step, PageDirection::Previous),
            Some(top)
        );
    }

    #[test]
    fn tall_focus_unit_uses_uniform_anchors_when_the_range_has_a_short_tail() {
        let top = 3_102.92;
        let bottom = 3_877.92;
        let preferred_step = FOCUS_UNIT_MIN_HEIGHT;
        let expected_step = (bottom - top) / 4.0;
        let mut current = top;
        let mut forward_distances = Vec::new();

        while let Some(target) =
            focus_scroll_target(current, top, bottom, preferred_step, PageDirection::Next)
        {
            forward_distances.push(target - current);
            current = target;
        }

        assert_eq!(forward_distances.len(), 4);
        assert!((current - bottom).abs() < 0.01);
        assert!(
            forward_distances
                .iter()
                .all(|distance| (*distance - expected_step).abs() < 0.01)
        );

        let mut reverse_distances = Vec::new();
        while let Some(target) = focus_scroll_target(
            current,
            top,
            bottom,
            preferred_step,
            PageDirection::Previous,
        ) {
            reverse_distances.push(current - target);
            current = target;
        }

        assert_eq!(reverse_distances.len(), 4);
        assert!((current - top).abs() < 0.01);
        assert!(
            reverse_distances
                .iter()
                .all(|distance| (*distance - expected_step).abs() < 0.01)
        );
    }

    #[test]
    fn focus_units_that_fit_the_viewport_remain_centered() {
        let paragraph =
            egui::Rect::from_min_size(egui::pos2(20.0, 500.0), egui::vec2(600.0, 180.0));
        let tall_but_visible =
            egui::Rect::from_min_size(egui::pos2(20.0, 500.0), egui::vec2(600.0, 360.0));

        assert!((focus_unit_target_offset_for_rect(paragraph, 800.0) - 620.0).abs() < f32::EPSILON);
        assert!(
            (focus_unit_target_offset_for_rect(tall_but_visible, 800.0) - 680.0).abs()
                < f32::EPSILON
        );
        assert!(oversized_focus_unit_scroll_bounds(tall_but_visible, 800.0, 400.0).is_none());
    }

    #[test]
    fn resizing_reclassifies_oversized_focus_units_and_preserves_visible_content() {
        let unit = egui::Rect::from_min_size(egui::pos2(20.0, 500.0), egui::vec2(600.0, 600.0));

        assert!(oversized_focus_unit_scroll_bounds(unit, 800.0, 400.0).is_none());
        assert!(oversized_focus_unit_scroll_bounds(unit, 500.0, 250.0).is_some());
        assert!(
            (focus_offset_after_viewport_resize(unit, 800.0, 500.0, 800.0) - 650.0).abs()
                < f32::EPSILON
        );
        assert!(
            (focus_offset_after_viewport_resize(unit, 500.0, 800.0, 650.0) - 800.0).abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn document_coordinate_rounding_is_not_a_viewport_resize() {
        let mut previous = egui::vec2(800.0, 1319.0);
        let mut maximum_delta = 0.0_f32;
        for step in 0..2000 {
            // min.y is below 2^14 and max.y is above it, so their f32
            // resolutions differ. Alternating ties expose the height jitter.
            let offset = 15719.001 + step as f32 / 512.0;
            let viewport =
                egui::Rect::from_min_size(egui::pos2(0.0, offset), egui::vec2(800.0, 1319.0));
            maximum_delta = maximum_delta.max((previous.y - viewport.height()).abs());
            assert!(!focus_viewport_height_changed(previous, viewport.size()));
            previous = viewport.size();
        }
        assert!(
            maximum_delta > super::MOTION_EPSILON,
            "reproduce the old false resize"
        );
        assert!(focus_viewport_height_changed(
            previous,
            egui::vec2(800.0, 1320.0)
        ));
    }

    #[test]
    fn width_only_viewport_changes_do_not_interrupt_vertical_focus_scrolling() {
        let previous = egui::vec2(1_100.0, 775.5);

        assert!(!focus_viewport_height_changed(
            previous,
            egui::vec2(1_084.0, 775.5)
        ));
        assert!(focus_viewport_height_changed(
            previous,
            egui::vec2(1_100.0, 760.0)
        ));
    }

    #[test]
    fn final_short_focus_unit_has_a_reachable_centered_scroll_target() {
        let viewport_height = 800.0;
        let content_height = 820.0;
        let final_line =
            egui::Rect::from_min_size(egui::pos2(20.0, 780.0), egui::vec2(600.0, 40.0));
        let target = focus_unit_target_offset_for_rect(final_line, viewport_height);
        let maximum_offset =
            focus_scroll_content_height(content_height, viewport_height) - viewport_height;

        assert!(target > content_height);
        assert!(target <= maximum_offset);
    }

    #[test]
    fn sentence_reflow_keeps_anchor_screen_position_when_content_grows_or_shrinks() {
        use super::reflow_anchor_offset;
        let viewport_height = 800.0;
        // A visible paragraph opening stays at 120px even after crossing the
        // oversized-unit threshold; a clipped current line also stays in place.
        for screen_y in [120.0, -8.0] {
            for (content_y, content_height) in [(500.0, 1800.0), (920.0, 2600.0), (410.0, 1500.0)] {
                let offset =
                    reflow_anchor_offset(content_y, screen_y, viewport_height, content_height);
                assert!((content_y + viewport_height * 0.5 - offset - screen_y).abs() < 0.01);
            }
        }
    }

    #[test]
    fn sentence_reflow_anchor_only_clamps_to_document_scroll_bounds() {
        use super::reflow_anchor_offset;
        assert_eq!(reflow_anchor_offset(0.0, 900.0, 800.0, 1000.0), 0.0);
        let max = focus_scroll_content_height(1000.0, 800.0) - 800.0;
        assert_eq!(reflow_anchor_offset(5000.0, 0.0, 800.0, 1000.0), max);
    }

    #[test]
    fn focus_unit_screen_position_tracks_the_highlight_center_and_scroll_offset() {
        let page_rect = egui::Rect::from_min_size(egui::pos2(40.0, 80.0), egui::vec2(800.0, 600.0));
        let unit = egui::Rect::from_min_size(egui::pos2(20.0, 500.0), egui::vec2(600.0, 48.0));
        let padding = 300.0;
        let centered_offset = focus_unit_target_offset_for_rect(unit, page_rect.height());

        let anchored = focus_unit_screen_center_y(unit, centered_offset, padding, page_rect);
        let moving = focus_unit_screen_center_y(unit, centered_offset - 75.0, padding, page_rect);

        assert!((anchored - 284.0).abs() < f32::EPSILON);
        assert!((moving - anchored - 75.0).abs() < f32::EPSILON);
    }

    #[test]
    fn focus_scroll_duration_scales_with_distance_and_stays_bounded() {
        assert_eq!(focus_scroll_duration(20.0), FOCUS_SCROLL_MIN_DURATION);
        assert!(
            focus_scroll_duration(220.0).abs_diff(Duration::from_millis(220))
                < Duration::from_micros(1)
        );
        assert_eq!(focus_scroll_duration(2_000.0), FOCUS_SCROLL_MAX_DURATION);
    }

    #[test]
    fn focus_scroll_uses_smooth_acceleration_and_deceleration() {
        let mut motion =
            Motion::settled_with_curve(0.0, Duration::from_millis(200), MotionCurve::EaseInOut);
        motion.animate_to(100.0);

        motion.advance(Duration::from_millis(50));
        assert!(motion.value < 25.0);
        motion.advance(Duration::from_millis(50));
        assert!((motion.value - 50.0).abs() < f32::EPSILON);
        motion.advance(Duration::from_millis(50));
        assert!(motion.value > 75.0);
        motion.advance(Duration::from_millis(50));
        assert!((motion.value - 100.0).abs() < f32::EPSILON);
    }

    #[test]
    fn focus_scroll_preserves_raster_phase_and_stops_at_the_exact_target() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for (start, target) in [(100.375, 321.1875), (321.1875, 100.375)] {
                let duration = Duration::from_millis(256);
                let mut motion = Motion::settled_with_curve(start, duration, MotionCurve::EaseInOut);
                motion.animate_to(target);
                let mut previous = start;
                for _ in 0..32 {
                    motion.advance(Duration::from_millis(8));
                    let offset = motion.focus_scroll_offset(scale);
                    assert!((offset - previous) * (target - start) >= 0.0);
                    assert!((offset - motion.value).abs() * scale <= 0.501);
                    if offset != target {
                        let pixels = (offset - start) * scale;
                        assert!((pixels - pixels.round()).abs() < 0.001);
                    }
                    previous = offset;
                }
                assert_eq!(previous, target);
            }
        }
    }

    #[test]
    fn viewport_changes_reschedule_visible_translation() {
        assert!(matches!(
            SnapshotEffects::viewport_change().translation,
            FollowUp::Run
        ));
        assert!(matches!(
            SnapshotEffects::static_content_change().translation,
            FollowUp::None
        ));
    }

    #[test]
    fn motion_reaches_its_target_with_ease_out_timing() {
        let mut motion = Motion::settled(0.0);

        assert!(motion.animate_to(1.0));
        motion.advance(MOTION_DURATION / 2);
        assert!(motion.value > 0.5);
        assert!(motion.is_animating());

        motion.advance(MOTION_DURATION / 2);
        assert!((motion.value - 1.0).abs() <= f32::EPSILON);
        assert!(!motion.is_animating());
    }

    #[test]
    fn motion_can_reverse_without_jumping() {
        let mut motion = Motion::settled(0.0);
        motion.animate_to(1.0);
        motion.advance(MOTION_DURATION / 3);
        let value_before_reverse = motion.value;

        assert!(motion.animate_to(0.0));
        assert!((motion.value - value_before_reverse).abs() <= f32::EPSILON);
        motion.advance(MOTION_DURATION);
        assert!(motion.value.abs() <= f32::EPSILON);
        assert!(!motion.is_visible());
    }

    #[test]
    fn toolbar_hide_delay_is_cancelled_when_pointer_returns() {
        let now = Instant::now();
        let mut ui = ReaderUiState {
            classic_sidebar: crate::reader::chrome::SidebarState::default(),
            opening_toolbar_pending: false,
            sidebar_open: false,
            sidebar_pinned: false,
            sidebar_width: super::egui_view::SIDEBAR_WIDTH,
            sidebar_display_width: super::egui_view::SIDEBAR_WIDTH,
            sidebar_tab: SidebarTab::Toc,
            toolbar_hovered: false,
            toolbar_hide_at: None,
            overlay: ReaderOverlay::None,
            assistant_panel: None,
            assistant_presentation: crate::reader::AssistantPresentation::Popup,
            assistant_keyboard_focus: false,
            assistant_width: super::egui_view::ASSISTANT_WIDTH,
            toolbar_motion: Motion::settled_with_duration(0.0, TOOLBAR_MOTION_DURATION),
            sidebar_motion: Motion::settled(0.0),
            assistant_motion: Motion::settled(0.0),
            menu_motion: Motion::settled(0.0),
            focus_scroll_motion: None,
            focus_navigation_repeat: Default::default(),
            last_motion_tick: None,
            wheel_accumulator: 0.0,
            last_wheel_turn: None,
            focus_wheel: focus_wheel::Navigation::default(),
            expanded_toc: HashSet::new(),
            last_auto_scrolled_toc: None,
            toc_keyboard_row: None,
            last_auto_scrolled_toc_keyboard_row: None,
            focus_actions_visible: false,
            focus_footnotes_visible: false,
            focus_footnote_scroll_delta: 0.0,
            focus_footnote_scroll_positions: HashMap::new(),
            focus_footnote_modifier_tap: super::egui_view::ModifierTapState::Idle,
        };

        ui.reveal_toolbar(now);
        ui.toolbar_motion.advance(TOOLBAR_MOTION_DURATION);
        ui.schedule_toolbar_hide(now);
        assert_eq!(ui.toolbar_hide_at, Some(now + TOOLBAR_HIDE_DELAY));

        ui.reveal_toolbar(now + TOOLBAR_HIDE_DELAY / 2);
        assert!(ui.toolbar_hide_at.is_none());
        assert!((ui.toolbar_motion.target - 1.0).abs() <= f32::EPSILON);
    }

    #[test]
    fn stationary_pointer_does_not_keep_postponing_toolbar_hide() {
        let now = Instant::now();
        let mut ui = ReaderUiState {
            classic_sidebar: crate::reader::chrome::SidebarState::default(),
            opening_toolbar_pending: false,
            sidebar_open: false,
            sidebar_pinned: false,
            sidebar_width: super::egui_view::SIDEBAR_WIDTH,
            sidebar_display_width: super::egui_view::SIDEBAR_WIDTH,
            sidebar_tab: SidebarTab::Toc,
            toolbar_hovered: false,
            toolbar_hide_at: None,
            overlay: ReaderOverlay::None,
            assistant_panel: None,
            assistant_presentation: crate::reader::AssistantPresentation::Popup,
            assistant_keyboard_focus: false,
            assistant_width: super::egui_view::ASSISTANT_WIDTH,
            toolbar_motion: Motion::settled_with_duration(0.0, TOOLBAR_MOTION_DURATION),
            sidebar_motion: Motion::settled(0.0),
            assistant_motion: Motion::settled(0.0),
            menu_motion: Motion::settled(0.0),
            focus_scroll_motion: None,
            focus_navigation_repeat: Default::default(),
            last_motion_tick: None,
            wheel_accumulator: 0.0,
            last_wheel_turn: None,
            focus_wheel: focus_wheel::Navigation::default(),
            expanded_toc: HashSet::new(),
            last_auto_scrolled_toc: None,
            toc_keyboard_row: None,
            last_auto_scrolled_toc_keyboard_row: None,
            focus_actions_visible: false,
            focus_footnotes_visible: false,
            focus_footnote_scroll_delta: 0.0,
            focus_footnote_scroll_positions: HashMap::new(),
            focus_footnote_modifier_tap: super::egui_view::ModifierTapState::Idle,
        };

        assert!(ui.set_toolbar_hovered(true, now));
        assert!(ui.set_toolbar_hovered(false, now + Duration::from_millis(20)));
        let hide_at = ui.toolbar_hide_at;

        assert!(!ui.set_toolbar_hovered(false, now + Duration::from_millis(200)));
        assert_eq!(ui.toolbar_hide_at, hide_at);
    }

    #[test]
    fn shelf_metadata_overrides_a_hash_based_parser_title() {
        let shelf_metadata = BookDisplayMetadata {
            id: "shelf-id".into(),
            title: "情景学习".into(),
            authors: Vec::new(),
        };

        let resolved = resolve_book_display_metadata(
            Some(shelf_metadata.clone()),
            "parsed-id",
            "21f76642e79935732871e58d99d4e7eb4e890a8ae1ed93f859097b655a37e434",
            &[],
        );

        assert_eq!(resolved, shelf_metadata);
    }

    #[test]
    fn parsed_metadata_remains_the_fallback_for_external_files() {
        let authors = vec!["作者".to_owned()];
        let resolved = resolve_book_display_metadata(None, "parsed-id", "外部文件", &authors);

        assert_eq!(resolved.id, "parsed-id");
        assert_eq!(resolved.title, "外部文件");
        assert_eq!(resolved.authors, authors);
    }

    #[test]
    fn translation_error_notice_auto_dismisses_after_three_seconds() {
        let now = Instant::now();
        let mut translation = TranslationUiState::default();
        translation.show_error("测试错误".into(), now);

        assert_eq!(
            translation.dismiss_at,
            Some(now + NOTICE_AUTO_DISMISS_DELAY)
        );
        assert!(!translation.dismiss_if_due(now + NOTICE_AUTO_DISMISS_DELAY / 2));
        assert_eq!(translation.error.as_deref(), Some("测试错误"));

        assert!(translation.dismiss_if_due(now + NOTICE_AUTO_DISMISS_DELAY));
        assert!(translation.error.is_none());
        assert!(translation.dismiss_at.is_none());
    }

    #[test]
    fn manually_dismissing_translation_notice_cancels_auto_dismiss() {
        let mut translation = TranslationUiState::default();
        translation.show_error("测试错误".into(), Instant::now());

        translation.clear_error();

        assert!(translation.error.is_none());
        assert!(translation.dismiss_at.is_none());
    }

    #[test]
    fn every_transient_message_gets_a_fresh_auto_dismiss_deadline() {
        let now = Instant::now();
        let mut timer = TransientMessageTimer::default();
        let mut message = Some("first".to_owned());

        assert!(!timer.advance(&mut message, now));
        assert_eq!(timer.dismiss_at, Some(now + NOTICE_AUTO_DISMISS_DELAY));

        let replacement_time = now + NOTICE_AUTO_DISMISS_DELAY / 2;
        message = Some("second".to_owned());
        assert!(!timer.advance(&mut message, replacement_time));
        assert_eq!(
            timer.dismiss_at,
            Some(replacement_time + NOTICE_AUTO_DISMISS_DELAY)
        );
        assert!(!timer.advance(
            &mut message,
            replacement_time + NOTICE_AUTO_DISMISS_DELAY / 2
        ));
        assert!(timer.advance(&mut message, replacement_time + NOTICE_AUTO_DISMISS_DELAY));
        assert!(message.is_none());
        assert!(timer.dismiss_at.is_none());
    }

    #[test]
    fn repeating_a_notice_restarts_its_auto_dismiss_deadline() {
        let now = Instant::now();
        let mut timer = TransientMessageTimer::default();
        let mut message = None;
        timer.show(&mut message, "copied".into(), now);

        let repeated_at = now + NOTICE_AUTO_DISMISS_DELAY / 2;
        timer.show(&mut message, "copied".into(), repeated_at);

        assert_eq!(message.as_deref(), Some("copied"));
        assert_eq!(
            timer.dismiss_at,
            Some(repeated_at + NOTICE_AUTO_DISMISS_DELAY)
        );
    }
}
