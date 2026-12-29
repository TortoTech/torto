//! Regression coverage for the reader's left sidebar and its highlight list.
//!
//! Books whose chapters are reading units inside one spine file (a single
//! concatenated HTML document, as the importer and PDF OCR produce) keep one
//! spine index for the whole book, so a jump from the highlight list changes
//! the reading unit without changing the section.

use std::sync::Arc;

use crate::reader::*;
use rebook_publication::{
    Block, BlockStyle, Book, BookSource, Inline, Metadata, PublicationError, PublicationId,
    PublicationUrl, RasterResource, Resource, Section, SectionAnchor, SourceAnchor, SourceRange,
    SpineItem, SpineItemId, TextBlock, TextBlockKind, TextRun, TextStyle, TocEntry,
};

const SCREEN: egui::Vec2 = egui::vec2(1400.0, 900.0);
const CHAPTERS: usize = 15;
const PARAGRAPHS_PER_CHAPTER: usize = 20;
const CHAPTER: &str = "chapter";

#[test]
fn issue75_programmatic_scroll_after_content_growth_does_not_acquire_rebound_velocity() {
    let ctx = egui::Context::default();
    let run = |height, target: Option<f32>| {
        let mut observed = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("focus-issue75")
                    .auto_shrink([false, false])
                    .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR);
                if let Some(target) = target {
                    area = area.vertical_scroll_offset(target);
                }
                let result = area.show_viewport(ui, |ui, viewport| {
                    ui.set_height(height);
                    viewport.min.y
                });
                observed = Some((
                    result.inner,
                    result.state.unclamped_offset().y,
                    result.state.velocity().y,
                    result.id,
                ));
            },
        );
        output.textures_delta.clear();
        observed.unwrap()
    };
    run(2_000.0, Some(0.0));
    run(2_000.0, None);
    let target = 15_000.0;
    let (presented, saved, velocity, _) = run(20_000.0, Some(target));
    assert!((presented - target).abs() < 0.01);
    assert!(
        (saved - target).abs() < 0.01,
        "explicit jump drifted to {saved}, velocity={velocity}"
    );
    assert_eq!(velocity, 0.0);
    for _ in 0..8 {
        let (presented, saved, velocity, _) = run(20_000.0, None);
        assert!((presented - target).abs() < 0.01 && (saved - target).abs() < 0.01);
        assert_eq!(velocity, 0.0);
    }
    let (_, _, _, id) = run(2_000.0, Some(0.0));
    let mut state = egui::scroll_area::State::load(&ctx, id).unwrap();
    state.set_offset(egui::vec2(0.0, target));
    state.store(&ctx, id);
    let (presented, saved, velocity, _) = run(20_000.0, None);
    assert_eq!((presented, saved, velocity), (target, target, 0.0));
    // Real out-of-range requests still obey the new content's bounds.
    let (_, saved, velocity, _) = run(2_000.0, Some(target));
    assert!(saved < 2_000.0);
    assert_eq!(velocity, 0.0);
}

#[test]
fn issue75_shelf_resume_after_a_short_book_keeps_the_saved_paragraph_visible() {
    let (reader, section) = chapter_book(ReadingMode::Focus);
    let target = range_at(&section, "p219");
    let mut locator = reader.reader.current_locator();
    locator.source = Some(target.clone());
    let mut short_book = reader.source.book().clone();
    short_book.table_of_contents.clear();
    let mut short_section = section;
    short_section.blocks.truncate(1);
    short_section.anchors.clear();
    drop(reader);
    let ctx = egui::Context::default();
    let mut short = source_reader(
        Arc::new(SingleSpineBook {
            book: short_book,
            section: short_section,
        }),
        ReadingMode::Focus,
        None,
        None,
    );
    for _ in 0..4 {
        issue75_frame(&ctx, &mut short);
    }
    drop(short);
    let root = std::env::temp_dir().join(format!("torto-issue75-resume-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store =
        crate::sync::SyncStore::open_at(root.join("sync.sqlite3"), "issue75-resume").unwrap();
    store
        .save_progress("sidebar-scroll-regression", &locator)
        .unwrap();
    let (mut resumed, _) =
        chapter_book_with_progress(ReadingMode::Focus, Some(store.clone()), Some(target));
    for _ in 0..12 {
        issue75_frame(&ctx, &mut resumed);
        assert_eq!(shown_node(&resumed).as_deref(), Some("p219"));
        assert_focus_visible(&resumed);
    }
    drop(resumed);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn issue75_previous_chapter_keeps_its_last_focus_unit_visible_after_entry() {
    let (mut reader, _) = chapter_book(ReadingMode::Focus);
    let ctx = egui::Context::default();
    for _ in 0..4 {
        issue75_frame(&ctx, &mut reader);
    }
    toc_jump(&mut reader, "Chapter 5");
    for _ in 0..4 {
        issue75_frame(&ctx, &mut reader);
    }
    reader.go_to_adjacent_section(PageDirection::Previous);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while reader.pending_reading_unit_turn.is_some() {
        assert!(std::time::Instant::now() < deadline);
        reader.retry_pending_reading_unit_turn();
        std::thread::yield_now();
    }
    for _ in 0..10 {
        issue75_frame(&ctx, &mut reader);
        assert_eq!(
            shown_node(&reader).as_deref(),
            Some("p99"),
            "{}",
            state_line(&reader)
        );
        let unit = &reader.focus_units[reader.focus_unit_index];
        let viewport = reader.scroll_viewport.unwrap();
        let center = unit.rect.center().y + reader.scroll_content_padding(viewport.size.y)
            - viewport.offset_y;
        assert!(
            (0.0..viewport.size.y).contains(&center),
            "focus is outside the viewport: {}",
            state_line(&reader)
        );
    }
}

#[test]
fn focus_section_round_trip_restores_each_units_paragraph_and_screen_position() {
    let (mut reader, section) = chapter_book(ReadingMode::Focus);
    let ctx = egui::Context::default();
    for _ in 0..4 { issue75_frame(&ctx, &mut reader); }
    click_highlight(&mut reader, range_at(&section, "p107"));
    for _ in 0..4 { issue75_frame(&ctx, &mut reader); }
    assert_eq!(shown_node(&reader).as_deref(), Some("p107"));
    let original = reader.scroll_viewport.unwrap().offset_y;
    let turn = |reader: &mut DesktopReader, direction| {
        reader.go_to_adjacent_section(direction);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while reader.pending_reading_unit_turn.is_some() {
            assert!(std::time::Instant::now() < deadline);
            reader.retry_pending_reading_unit_turn();
            std::thread::yield_now();
        }
        for _ in 0..4 { issue75_frame(&ctx, reader); }
    };
    turn(&mut reader, PageDirection::Next);
    reader.highlights.clear();
    click_highlight(&mut reader, range_at(&section, "p132"));
    for _ in 0..4 { issue75_frame(&ctx, &mut reader); }
    let next = reader.scroll_viewport.unwrap().offset_y;
    turn(&mut reader, PageDirection::Previous);
    assert_eq!(shown_node(&reader).as_deref(), Some("p107"));
    assert!((reader.scroll_viewport.unwrap().offset_y - original).abs() < 0.1);
    assert_focus_visible(&reader);
    turn(&mut reader, PageDirection::Next);
    assert_eq!(shown_node(&reader).as_deref(), Some("p132"));
    assert!((reader.scroll_viewport.unwrap().offset_y - next).abs() < 0.1);
    assert_focus_visible(&reader);
}

#[test]
#[ignore = "requires TORTO_ISSUE75_BOOK; local book only, no AI or personal settings"]
fn issue75_local_algorithm_previous_chapter_and_shelf_resume_keep_focus_visible() {
    let opened = rebook_formats::open_file(std::path::PathBuf::from(
        std::env::var_os("TORTO_ISSUE75_BOOK").unwrap(),
    ))
    .unwrap();
    let source = opened.source();
    let mut reader = source_reader(source.clone(), ReadingMode::Focus, None, None);
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(2.0);
    let chapter = reader
        .reader
        .toc_items()
        .iter()
        .find(|item| item.label.starts_with("1.3 "))
        .unwrap()
        .label
        .clone();
    toc_jump(&mut reader, &chapter);
    for _ in 0..5 {
        issue75_frame(&ctx, &mut reader);
    }
    reader.go_to_adjacent_section(PageDirection::Previous);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while reader.pending_reading_unit_turn.is_some() {
        assert!(std::time::Instant::now() < deadline);
        reader.retry_pending_reading_unit_turn();
        std::thread::yield_now();
    }
    for _ in 0..12 {
        issue75_frame(&ctx, &mut reader);
        assert_eq!(
            reader.focus_unit_index + 1,
            reader.focus_units.len(),
            "previous chapter did not select its last block: {}",
            state_line(&reader)
        );
        assert_focus_visible(&reader);
    }
    assert!(reader.current_chapter_title().contains("1.2"));
    let target = reader.progress_source_range().unwrap();
    eprintln!(
        "#75 previous chapter: {}, node={}",
        reader.current_chapter_title(),
        target.start.node
    );
    let mut locator = reader.reader.current_locator();
    locator.source = Some(target.clone());
    let root = std::env::temp_dir().join(format!("torto-issue75-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = crate::sync::SyncStore::open_at(root.join("sync.sqlite3"), "issue75").unwrap();
    store
        .save_progress(&source.book().id.to_string(), &locator)
        .unwrap();
    // Reuse the same GUI context, as the shelf does, but first display a much
    // shorter reading unit so the old ScrollArea bounds cannot fit the resume.
    let short = reader
        .reader
        .toc_items()
        .iter()
        .find(|item| item.label.starts_with("1.3 "))
        .unwrap()
        .label
        .clone();
    toc_jump(&mut reader, &short);
    for _ in 0..5 {
        issue75_frame(&ctx, &mut reader);
    }
    drop(reader);
    let mut resumed = source_reader(
        source,
        ReadingMode::Focus,
        Some(store.clone()),
        Some(target.clone()),
    );
    for _ in 0..12 {
        issue75_frame(&ctx, &mut resumed);
        assert!(
            resumed.focus_units[resumed.focus_unit_index]
                .paint_ranges
                .iter()
                .any(|r| source_range_contains_anchor(r, &target.start)),
            "resume changed the focus: {}",
            state_line(&resumed)
        );
        assert_focus_visible(&resumed);
    }
    eprintln!(
        "#75 shelf resume: node={} remained visible",
        target.start.node
    );
    drop(resumed);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

fn issue75_frame(ctx: &egui::Context, reader: &mut DesktopReader) {
    frame(ctx, reader);
    for _ in 0..4 {
        if reader.semantic_layout.pending_viewport.is_none() {
            return;
        }
        super::semantic_layout::tests::finish_test_viewport_reflow(reader);
        frame(ctx, reader);
    }
    assert!(
        reader.semantic_layout.pending_viewport.is_none(),
        "viewport failed to settle"
    );
}

fn assert_focus_visible(reader: &DesktopReader) {
    let viewport = reader.scroll_viewport.unwrap();
    let rect = reader.focus_units[reader.focus_unit_index].rect;
    let top = rect.top() + reader.scroll_content_padding(viewport.size.y) - viewport.offset_y;
    let bottom = top + rect.height();
    assert!(
        top < viewport.size.y && bottom > 0.0,
        "focus scrolled outside the viewport: {}",
        state_line(reader)
    );
}

#[test]
fn search_jump_clears_a_previous_toc_override_and_pending_navigation() {
    let (mut reader, section) = chapter_book(ReadingMode::Focus);
    toc_jump(&mut reader, "Chapter 1");
    let range = range_at(&section, "p100");
    reader.go_to_search_result(&crate::plugins::BookSearchResult {
        section_index: 0, section_title: "Chapter 5".into(), excerpt: "Paragraph".into(),
        excerpt_match: 0..9, matched_text: "Paragraph".into(), block_kind: "Paragraph".into(), range: range.clone(),
    });
    assert!(reader.focus_toc_override.is_none());
    assert!(reader.pending_toc_navigation.is_none());
    assert_eq!(reader.focus_anchor, Some(range.start));
    assert_eq!(reader.current_chapter_title(), "Chapter 5");
}

struct EmptyHighlights;

impl crate::highlights::HighlightRepository for EmptyHighlights {
    fn highlights_for_book(
        &self,
        _: &str,
    ) -> crate::highlights::HighlightResult<Vec<StoredHighlight>> {
        Ok(Vec::new())
    }
    fn insert_highlight(&self, _: &StoredHighlight) -> crate::highlights::HighlightResult<()> {
        unreachable!()
    }
    fn update_highlight(&self, _: &StoredHighlight) -> crate::highlights::HighlightResult<bool> {
        unreachable!()
    }
    fn remove_highlight(&self, _: &str) -> crate::highlights::HighlightResult<bool> {
        unreachable!()
    }
}

struct SingleSpineBook {
    book: Book,
    section: Section,
}

impl BookSource for SingleSpineBook {
    fn book(&self) -> &Book {
        &self.book
    }
    fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
        Ok(self.section.clone())
    }
    fn resource(&self, _: &PublicationUrl) -> Result<Resource, PublicationError> {
        unreachable!()
    }
    fn raster_resource(
        &self,
        _: &PublicationUrl,
    ) -> Result<Option<RasterResource>, PublicationError> {
        Ok(Some(RasterResource {
            width: 80,
            height: 100,
            pixels: vec![255; 80 * 100 * 4].into(),
        }))
    }
}

fn paragraph(spine: &SpineItemId, index: usize) -> Block {
    let text = format!(
        "Paragraph {index}. {}",
        "A sentence that wraps a few times across the reading column. ".repeat(3)
    );
    let start = SourceAnchor {
        spine: spine.clone(),
        node: format!("p{index}"),
        text_offset: 0,
    };
    Block::Text(TextBlock {
        kind: TextBlockKind::Paragraph,
        source: Some(SourceRange {
            start: start.clone(),
            end: SourceAnchor {
                text_offset: text.chars().count() as u64,
                ..start
            },
        }),
        content: vec![Inline::Text(TextRun {
            text,
            style: TextStyle::default(),
            link: None,
        })],
        style: BlockStyle::default(),
    })
}

/// One spine file holding `CHAPTERS` chapters, each pointed at by a TOC
/// fragment, exactly like a book whose chapters live in a shared resource.
fn chapter_book(reading_mode: ReadingMode) -> (DesktopReader, Section) {
    chapter_book_with_progress(reading_mode, None, None)
}

#[allow(
    clippy::too_many_lines,
    reason = "the fixture keeps the book, its section, and the reader wiring in one readable place"
)]
fn chapter_book_with_progress(
    reading_mode: ReadingMode,
    progress_store: Option<crate::sync::SyncStore>,
    restored_source_range: Option<SourceRange>,
) -> (DesktopReader, Section) {
    let spine = SpineItemId::new(CHAPTER).unwrap();
    let href = PublicationUrl::parse("chapter.xhtml").unwrap();
    let blocks = (0..CHAPTERS * PARAGRAPHS_PER_CHAPTER)
        .map(|index| paragraph(&spine, index))
        .collect::<Vec<_>>();
    let chapter_start = |chapter: usize| {
        block_source_range(&blocks[chapter * PARAGRAPHS_PER_CHAPTER])
            .unwrap()
            .start
            .clone()
    };
    let anchors = (0..CHAPTERS)
        .map(|chapter| SectionAnchor {
            page_label: None,
            fragment: format!("nav_point_{chapter}"),
            source: chapter_start(chapter),
        })
        .collect();
    let section = Section {
        id: spine.clone(),
        href: href.clone(),
        blocks,
        anchors,
    };
    let book = Book {
        id: PublicationId::new("sidebar-scroll-regression").unwrap(),
        metadata: Metadata {
            languages: vec!["en-US".into()],
            ..Metadata::default()
        },
        cover: None,
        sections: vec![SpineItem {
            id: spine,
            href: href.clone(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: vec![],
        }],
        table_of_contents: (0..CHAPTERS)
            .map(|chapter| TocEntry {
                label: format!("Chapter {chapter}"),
                href: Some(
                    PublicationUrl::parse(&format!("chapter.xhtml#nav_point_{chapter}")).unwrap(),
                ),
                children: vec![],
            })
            .collect(),
    };
    let source: Arc<dyn BookSource> = Arc::new(SingleSpineBook {
        book,
        section: section.clone(),
    });
    let reader = source_reader(source, reading_mode, progress_store, restored_source_range);
    (reader, section)
}

fn source_reader(
    source: Arc<dyn BookSource>,
    reading_mode: ReadingMode,
    progress_store: Option<crate::sync::SyncStore>,
    restored_source_range: Option<SourceRange>,
) -> DesktopReader {
    let book_id = source.book().id.to_string();
    let settings = PluginSettings::default().with_test_model();
    let rewrite_source = Arc::new(RewriteBookSource::new(source.clone()));
    let translation_source = Arc::new(TranslationBookSource::new(
        rewrite_source.clone(),
        settings.translation_mode,
    ));
    let semantic_source = Arc::new(SemanticLayoutSource::new(
        translation_source.clone(),
        rewrite_source.clone(),
    ));
    let structure_source = Arc::new(ParagraphStructureSource::new(semantic_source.clone()));
    let mut session = rebook_reader::ReaderSession::open_with_fonts(
        structure_source.clone(),
        rebook_layout::LayoutViewport::new(800, 600).unwrap(),
        rebook_layout::ReaderStyle {
            spread: rebook_layout::SpreadMode::Scroll,
            typesetting: rebook_layout::ReaderTypesetting::unified(),
            ..rebook_layout::ReaderStyle::default()
        },
        crate::fonts::embedded_reader_fonts(),
    )
    .unwrap();
    if let Some(store) = &progress_store
        && let Some(progress) = store.load_progress(&book_id).unwrap()
    {
        session.restore_locator(&progress.locator).unwrap();
    }
    let mut reader = DesktopReader::new(
        session,
        DesktopReaderResources {
            source: structure_source.clone(),
            media_source: None,
            rewrite_source,
            translation_source,
            semantic_source,
            structure_source,
            pdf_ocr_controller: None,
            pdf_ocr_available: false,
            pdf_ocr_mode: PdfOcrViewMode::Original,
            cover: None,
            format: BookFormat::Epub,
            book_id: book_id.clone(),
            display_metadata: BookDisplayMetadata {
                id: book_id,
                title: "Fixture".into(),
                authors: vec![],
            },
            pdf_metadata_missing: PdfMetadataMissing {
                title: false,
                authors: false,
            },
            highlight_store: HighlightStore::from_repository(EmptyHighlights),
            highlights: vec![],
            progress_store,
            restored_source_range,
            plugin_settings: settings,
            language: AppLanguage::English,
            reading_mode,

            configured_typesetting: Default::default(),
            focus_style: crate::preferences::FocusStyle::default(),
            hide_cursor_in_focus_mode: false,
            selection_granularity: SelectionGranularity::Free,
            shortcuts: ShortcutPreferences::default(),
            sync_settings: SyncSettings::new_device(),
            sync_password: String::new(),
            source_path: std::path::PathBuf::new(),
        },
    );
    reader.ui.sidebar_open = true;
    reader.ui.sidebar_pinned = reading_mode == ReadingMode::Classic;
    reader.ui.sidebar_motion = Motion::settled(1.0);
    reader
}

fn frame(ctx: &egui::Context, reader: &mut DesktopReader) {
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SCREEN)),
            ..Default::default()
        },
        |root| {
            reader.ui(root, None, false);
        },
    );
    output.textures_delta.clear();
    // The desktop shell builds the Vello scene right after the UI pass.
    drop(reader.page_scene());
}

fn frames(ctx: &egui::Context, reader: &mut DesktopReader, count: usize) {
    for _ in 0..count {
        frame(ctx, reader);
    }
}

/// Retracts the sidebar the way the toggle does, including its motion.
fn close_sidebar(ctx: &egui::Context, reader: &mut DesktopReader) {
    reader.set_sidebar_open(false);
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        frame(ctx, reader);
        if !reader.ui.sidebar_motion.is_animating() {
            break;
        }
    }
    frames(ctx, reader, 4);
}

/// Nodes of the pages the current layout shows at the current scroll offset.
fn visible_nodes(reader: &DesktopReader) -> Vec<String> {
    let Some(viewport) = reader.scroll_viewport else {
        return Vec::new();
    };
    let Some(layout) = reader.scroll_section.as_ref() else {
        return Vec::new();
    };
    layout
        .visible_pages(viewport)
        .into_iter()
        .flat_map(|position| {
            layout
                .pages
                .iter()
                .find(|entry| entry.position == position)
                .map(|entry| entry.page.content_sources())
                .unwrap_or_default()
        })
        .map(|range| range.start.node.clone())
        .collect()
}

/// The paragraph the reader shows, as the focus unit's first node.
fn shown_node(reader: &DesktopReader) -> Option<String> {
    reader
        .focus_units
        .get(reader.focus_unit_index)
        .map(|unit| unit.range.start.node.clone())
}

fn jump_to(reader: &mut DesktopReader, anchor: &SourceAnchor) {
    let result = reader.reader.go_to_source(anchor).unwrap();
    reader.apply_snapshot(result.snapshot, SnapshotEffects::navigation());
}

fn click_highlight(reader: &mut DesktopReader, range: SourceRange) {
    reader.highlights.push(StoredHighlight {
        id: "highlight".into(),
        book_id: reader.book_id.clone(),
        ranges: vec![range],
        quote: "quote".into(),
        note: None,
        created_at: 0,
    });
    reader.go_to_highlight("highlight");
}

fn anchor_at(section: &Section, node: &str) -> SourceAnchor {
    section
        .blocks
        .iter()
        .find_map(|block| {
            block_source_range(block)
                .filter(|range| range.start.node == node)
                .map(|range| range.start.clone())
        })
        .unwrap_or_else(|| panic!("no block with node {node}"))
}

fn range_at(section: &Section, node: &str) -> SourceRange {
    section
        .blocks
        .iter()
        .find_map(|block| {
            block_source_range(block)
                .filter(|range| range.start.node == node)
                .cloned()
        })
        .unwrap_or_else(|| panic!("no block with node {node}"))
}

/// Navigates through the table of contents, waiting for the background layout.
fn toc_jump(reader: &mut DesktopReader, label: &str) {
    let item = reader
        .reader
        .toc_items()
        .iter()
        .find(|item| item.label == label)
        .cloned()
        .unwrap_or_else(|| panic!("no table of contents entry labelled {label}"));
    reader.go_to_toc(&item.id, item.target.as_ref().expect("navigable entry"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while reader.pending_toc_navigation.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "toc navigation stalled"
        );
        reader.retry_pending_toc_navigation();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn focus_highlight_jump_lands_on_the_highlight_and_stays_there() {
    let (mut reader, section) = chapter_book(ReadingMode::Focus);
    let scratch = tempfile::tempdir().unwrap();
    let store =
        crate::sync::SyncStore::open_at(scratch.path().join("sync.sqlite3"), "sidebar-test").unwrap();
    reader.progress_store = Some(store.clone());
    let ctx = egui::Context::default();
    frames(&ctx, &mut reader, 4);

    // Reading the first chapter, reached the way the table of contents does.
    toc_jump(&mut reader, "Chapter 1");
    frames(&ctx, &mut reader, 6);
    assert_eq!(shown_node(&reader).as_deref(), Some("p20"));

    // Clicking a highlight from a much later chapter.
    let target = range_at(&section, "p205");
    click_highlight(&mut reader, target.clone());
    frames(&ctx, &mut reader, 4);
    assert_eq!(
        shown_node(&reader).as_deref(),
        Some("p205"),
        "the highlight jump did not move the reader to the highlight's paragraph: {}",
        state_line(&reader)
    );

    close_sidebar(&ctx, &mut reader);
    assert_eq!(
        shown_node(&reader).as_deref(),
        Some("p205"),
        "retracting the sidebar returned to the paragraph that was read before: {}",
        state_line(&reader)
    );
    assert!(
        reader
            .progress_source_range()
            .is_some_and(|range| range.start.node == "p205"),
        "the reading position did not follow the highlight: {}",
        state_line(&reader)
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    reader.dispatch_progress(&runtime);
    let saved = wait_for_saved_progress(&store, &reader.book_id);
    assert_eq!(
        saved
            .source
            .as_ref()
            .map(|range| range.start.node.as_str()),
        Some("p205"),
        "the saved position still points at the paragraph left behind"
    );
}

fn wait_for_saved_progress(store: &SyncStore, book: &str) -> rebook_publication::LocatorV1 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(saved) = store.load_progress(book).unwrap() {
            return saved.locator;
        }
        assert!(Instant::now() < deadline, "background progress save stalled");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn progress_focus_movement_does_not_wait_for_sqlite_and_coalesces_before_idle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.sqlite3");
    let store = SyncStore::open_at(path.clone(), "focus-test").unwrap();
    let (mut reader, _) = chapter_book_with_progress(ReadingMode::Focus, Some(store.clone()), None);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let layout = reader.current_scroll_layout().unwrap();
    reader.rebuild_focus_units(&layout);
    let blocker = rusqlite::Connection::open(path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    for index in 1..=5 {
        reader.set_focus_unit(index);
        reader.dispatch_progress(&runtime);
    }
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(1), "UI waited for SQLite: {elapsed:?}");
    assert_eq!(store.wake().snapshot().revision, 0);
    // The worker has time to encounter the busy writer. A newer gesture must
    // still reach the mailbox and invalidate that older transaction.
    std::thread::sleep(Duration::from_millis(400));
    reader.set_focus_unit(6);
    reader.dispatch_progress(&runtime);
    let expected = reader.progress_locator();
    blocker.execute_batch("ROLLBACK").unwrap();
    let saved = wait_for_saved_progress(&store, &reader.book_id);
    assert_eq!(saved, expected);
    assert_eq!(store.wake().snapshot().revision, 1);
    println!("FOCUS_PROGRESS five_moves_with_sqlite_locked={elapsed:?}");
}

#[test]
fn progress_close_and_cloud_check_flush_only_the_latest_page() {
    let dir = tempfile::tempdir().unwrap();
    let store = SyncStore::open_at(dir.path().join("progress.sqlite3"), "page-test").unwrap();
    let (mut reader, _) = classic_geometry_fixture(SpreadMode::Single);
    reader.progress_store = Some(store.clone());
    store.wake().protect_progress(&reader.book_id);
    let next = |reader: &mut DesktopReader| {
        let turn = reader.reader.turn_page(PageDirection::Next).unwrap();
        reader.apply_snapshot(turn.snapshot, SnapshotEffects::navigation());
    };
    next(&mut reader);
    let stale = reader.progress_save().unwrap();
    next(&mut reader);
    assert!(store.load_progress(&reader.book_id).unwrap().is_none());
    let check = reader.cloud_resume_check().unwrap();
    let (_, _, baseline) = check().unwrap();
    assert_eq!(baseline, reader.progress_locator());
    assert_eq!(store.load_progress(&reader.book_id).unwrap().unwrap().locator, baseline);
    next(&mut reader);
    let final_position = reader.progress_locator();
    assert_ne!(final_position, baseline);
    let close = reader.update_save_job();
    close().unwrap();
    stale.save().unwrap();
    assert_eq!(store.load_progress(&reader.book_id).unwrap().unwrap().locator, final_position);
}

#[test]
fn opening_book_keeps_its_precise_resume_anchor() {
    let (reader, section) = chapter_book(ReadingMode::Focus);
    let target = range_at(&section, "p1");
    let mut locator = reader.reader.current_locator();
    locator.source = Some(target.clone());
    let path = std::env::temp_dir().join(format!("torto-resume-{}.sqlite3", uuid::Uuid::new_v4()));
    let store = crate::sync::SyncStore::open_at(path.clone(), "resume-test").unwrap();
    store
        .save_progress("sidebar-scroll-regression", &locator)
        .unwrap();
    drop(reader);
    let (resumed, _) =
        chapter_book_with_progress(ReadingMode::Focus, Some(store.clone()), Some(target));
    assert_eq!(
        resumed.reader.current_locator().source.unwrap().start.node,
        "p0"
    );
    assert_eq!(resumed.progress_locator().source.unwrap().start.node, "p1");
    assert_eq!(
        store
            .load_progress("sidebar-scroll-regression")
            .unwrap()
            .unwrap()
            .locator,
        locator
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
}

#[test]
fn classic_highlight_jump_keeps_the_page_when_the_sidebar_is_retracted() {
    let (mut reader, section) = chapter_book(ReadingMode::Classic);
    let ctx = egui::Context::default();
    frames(&ctx, &mut reader, 4);

    let reading = anchor_at(&section, "p25");
    jump_to(&mut reader, &reading);
    frames(&ctx, &mut reader, 4);
    let early = visible_nodes(&reader);
    assert!(early.contains(&"p25".to_owned()), "{early:?}");

    let target = range_at(&section, "p205");
    click_highlight(&mut reader, target);
    frames(&ctx, &mut reader, 4);
    let jumped = visible_nodes(&reader);
    assert!(jumped.contains(&"p205".to_owned()), "{jumped:?}");
    let narrow = reader
        .canvas_size
        .expect("canvas while the sidebar is open");

    close_sidebar(&ctx, &mut reader);
    let wide = reader.canvas_size.expect("canvas after the sidebar closed");
    assert!(
        wide.0 > narrow.0,
        "the sidebar freed no width: {narrow:?} -> {wide:?}"
    );
    let after_close = visible_nodes(&reader);
    assert!(
        after_close.contains(&"p205".to_owned()),
        "closing the sidebar moved the page away from the highlight: {after_close:?}"
    );
}

/// Replays the two gestures on a real library book.
///
/// `TORTO_SIDEBAR_BOOK` is the book path and `TORTO_SIDEBAR_FROM` /
/// `TORTO_SIDEBAR_TO` are block node ids (for example `n925` -> `n1687`).
#[test]
#[ignore = "requires TORTO_SIDEBAR_BOOK; reads a real library book"]
fn real_book_sidebar_close_keeps_the_highlight_page() {
    let path = std::path::PathBuf::from(std::env::var("TORTO_SIDEBAR_BOOK").unwrap());
    let from = std::env::var("TORTO_SIDEBAR_FROM").unwrap_or_else(|_| "n925".into());
    let to = std::env::var("TORTO_SIDEBAR_TO").unwrap_or_else(|_| "n1687".into());
    let scratch = std::env::temp_dir().join(format!("torto-sidebar-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let store =
        crate::sync::SyncStore::open_at(scratch.join("sync.sqlite3"), "diagnostic").unwrap();
    let mut reader = open_reader(
        &path,
        crate::fonts::embedded_reader_fonts(),
        None,
        None,
        store,
    )
    .unwrap();
    reader.progress_store = None;
    println!(
        "mode={:?} spread={:?} pinned={} sections={}",
        reader.reading_mode,
        reader.reader.style().spread,
        reader.ui.sidebar_pinned,
        reader.source.book().sections.len(),
    );
    // Keep the book's own reading mode; the report is about the left sidebar.
    reader.ui.sidebar_open = true;
    reader.ui.sidebar_motion = Motion::settled(1.0);

    let sections = (0..reader.source.book().sections.len())
        .filter_map(|index| reader.source.parse_section(index).ok())
        .collect::<Vec<_>>();
    let range_of = |node: &str| {
        sections
            .iter()
            .flat_map(|section| section.blocks.iter())
            .find_map(|block| {
                block_source_range(block)
                    .filter(|range| range.start.node == node)
                    .cloned()
            })
            .unwrap_or_else(|| panic!("no block with node {node}"))
    };
    let ctx = egui::Context::default();
    frames(&ctx, &mut reader, 4);

    let reading = range_of(&from);
    jump_to(&mut reader, &reading.start);
    frames(&ctx, &mut reader, 4);
    println!("after reading {from}: {}", state_line(&reader));

    let target = range_of(&to);
    click_highlight(&mut reader, target.clone());
    frames(&ctx, &mut reader, 4);
    println!("after highlight {to}: {}", state_line(&reader));

    close_sidebar(&ctx, &mut reader);
    println!("after sidebar close: {}", state_line(&reader));
    assert_eq!(
        shown_node(&reader).as_deref(),
        Some(to.as_str()),
        "the highlight paragraph is not displayed: {}",
        state_line(&reader)
    );
    assert!(
        reader
            .progress_source_range()
            .is_some_and(|range| range.start.node == to),
        "the reading position did not follow the highlight: {}",
        state_line(&reader)
    );
}

#[test]
fn reading_position_changes_own_the_toc_keyboard_focus() {
    let (mut reader, section) = chapter_book(ReadingMode::Classic);
    let ctx = egui::Context::default();
    frames(&ctx, &mut reader, 4);

    toc_jump(&mut reader, "Chapter 1");
    frames(&ctx, &mut reader, 4);
    let toc_id = |label: &str| {
        reader
            .reader
            .toc_items()
            .iter()
            .find(|item| item.label == label)
            .map(|item| item.id.clone())
            .unwrap_or_else(|| panic!("no table of contents entry labelled {label}"))
    };
    let chapter_one = toc_id("Chapter 1");
    let chapter_two = toc_id("Chapter 2");
    assert_eq!(
        reader.snapshot.active_toc_id.as_deref(),
        Some(chapter_one.as_str()),
        "the fixture did not start on chapter one: {}",
        state_line(&reader)
    );

    // Keyboard focus resting on a later row stays usable while the reading
    // position moves inside the chapter being read.
    reader.ui.toc_keyboard_row = Some(8);
    reader.ui.last_auto_scrolled_toc_keyboard_row = Some(8);
    jump_to(&mut reader, &anchor_at(&section, "p25"));
    assert_eq!(
        reader.snapshot.active_toc_id.as_deref(),
        Some(chapter_one.as_str()),
        "the jump left chapter one: {}",
        state_line(&reader)
    );
    assert_eq!(
        reader.ui.toc_keyboard_row,
        Some(8),
        "a position change inside the chapter dropped the keyboard focus"
    );
    assert_eq!(
        reader.ui.last_auto_scrolled_toc_keyboard_row,
        Some(8),
        "a position change inside the chapter reset the focus scroll marker"
    );

    // Crossing into the next chapter drops the stale focus, so the sidebar
    // lights only the selected highlight.
    jump_to(&mut reader, &anchor_at(&section, "p45"));
    assert_eq!(
        reader.snapshot.active_toc_id.as_deref(),
        Some(chapter_two.as_str()),
        "the jump did not reach chapter two: {}",
        state_line(&reader)
    );
    assert_eq!(
        reader.ui.toc_keyboard_row, None,
        "the keyboard focus outlived the move to the next chapter"
    );
    assert_eq!(
        reader.ui.last_auto_scrolled_toc_keyboard_row, None,
        "the focus scroll marker outlived the move to the next chapter"
    );
}

#[test]
fn starting_a_toc_jump_clears_the_focus_while_layout_catches_up() {
    let (mut reader, _) = chapter_book(ReadingMode::Classic);
    let ctx = egui::Context::default();
    frames(&ctx, &mut reader, 4);

    toc_jump(&mut reader, "Chapter 1");
    frames(&ctx, &mut reader, 4);

    // Focus sits far down the list. Re-entering the chapter already being read
    // keeps the selected highlight where it is, so only the jump start itself
    // can clear the focus before the layout hands back its snapshot.
    reader.ui.toc_keyboard_row = Some(8);
    reader.ui.last_auto_scrolled_toc_keyboard_row = Some(8);
    let item = reader
        .reader
        .toc_items()
        .iter()
        .find(|item| item.label == "Chapter 1")
        .cloned()
        .unwrap_or_else(|| panic!("no table of contents entry labelled Chapter 1"));
    reader.go_to_toc(&item.id, item.target.as_ref().expect("navigable entry"));
    assert_eq!(
        reader.ui.toc_keyboard_row, None,
        "the focused row stayed lit while the navigation was in flight"
    );
    assert_eq!(
        reader.ui.last_auto_scrolled_toc_keyboard_row, None,
        "the focus scroll marker stayed lit while the navigation was in flight"
    );
}

/// Runs a reader frame with an explicit egui clock: egui only advances its
/// animation time through the input's `time` field, so tests that scroll
/// through egui's animated keyboard delta must supply it.
fn timed_frame(ctx: &egui::Context, reader: &mut DesktopReader, time: f64) {
    let mut output = ctx.run_ui(
        egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SCREEN)),
            ..Default::default()
        },
        |root| {
            reader.ui(root, None, false);
        },
    );
    output.textures_delta.clear();
    // The desktop shell builds the Vello scene right after the UI pass.
    drop(reader.page_scene());
}

#[test]
fn closing_the_left_sidebar_keeps_classic_scroll_text_stationary() {
    let ctx = egui::Context::default();
    let (mut reader, section) = chapter_book(ReadingMode::Classic);
    let mut time = 0.0;
    let mut frame = |reader: &mut DesktopReader| {
        time += 1.0 / 60.0;
        timed_frame(&ctx, reader, time);
    };

    // Park the viewport top in the middle of a paragraph the way reading
    // leaves it: the paragraph's start sits above the top edge.
    frame(&mut reader);
    issue75_frame(&ctx, &mut reader);
    let layout = reader.current_scroll_layout().unwrap();
    let inside = range_at(&section, "p5");
    let top = layout.source_top(&inside).unwrap();
    let viewport = reader
        .scroll_viewport
        .expect("scroll viewport after settling");
    let padding = reader.scroll_content_padding(viewport.size.y);
    // Park relative to wherever the settle left the view, so the parked depth
    // into the paragraph does not depend on the initial restore strategy.
    let current_visible_top = viewport.offset_y - padding;
    reader.pending_keyboard_scroll_delta = current_visible_top - (top + 60.0);
    // egui integrates the keyboard delta through a time-based scroll
    // animation that lasts at most 0.3 s of egui clock; run past it.
    for _ in 0..30 {
        frame(&mut reader);
    }

    let before = reader.scroll_viewport.unwrap();
    let visible_top = before.offset_y - reader.scroll_content_padding(before.size.y);
    assert!(
        (visible_top - (top + 60.0)).abs() < 1.0,
        "setup must park the viewport inside the paragraph, got {visible_top}"
    );
    let anchor = reader
        .capture_classic_reflow_anchor()
        .expect("classic scroll reflow anchor");
    assert_eq!(anchor.range.start.node, "p5");

    // Closing the pinned sidebar reflows the text to a wider viewport.
    reader.set_sidebar_open(false);
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        frame(&mut reader);
        if !reader.ui.sidebar_motion.is_animating() {
            break;
        }
    }
    frames(&ctx, &mut reader, 2);
    issue75_frame(&ctx, &mut reader);

    let after_layout = reader.current_scroll_layout().unwrap();
    let after = reader.scroll_viewport.unwrap();
    let restored_top = if anchor.uses_baseline {
        after_layout.source_baseline(&anchor.range)
    } else {
        after_layout.source_top(&anchor.range)
    }
    .unwrap();
    let padding = reader.scroll_content_padding(after.size.y);
    let drift = restored_top + padding - after.offset_y - anchor.screen_y;
    assert!(
        drift.abs() < 1.5,
        "the anchored text must keep its screen position, drift={drift}"
    );
    assert!(
        reader.scroll_target_source.is_none(),
        "the source-top rewind must not linger after the anchor restore"
    );
    assert!(
        after.offset_y > after_layout.source_top(&inside).unwrap() + padding + 1.0,
        "the view must not rewind to the paragraph's start"
    );
}

fn classic_geometry_frame(
    ctx: &egui::Context,
    reader: &mut DesktopReader,
    size: egui::Vec2,
    time: &mut f64,
) {
    *time += 0.05;
    reader.ui.last_motion_tick = Some(Instant::now() - Duration::from_millis(50));
    let mut output = ctx.run_ui(
        egui::RawInput {
            time: Some(*time),
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        },
        |root| {
            reader.ui(root, None, false);
        },
    );
    output.textures_delta.clear();
    drop(reader.page_scene());
}

fn settle_classic_geometry(
    ctx: &egui::Context,
    reader: &mut DesktopReader,
    size: egui::Vec2,
    time: &mut f64,
) {
    for _ in 0..32 {
        classic_geometry_frame(ctx, reader, size, time);
        if reader.ui.sidebar_motion.is_animating() || reader.ui.assistant_motion.is_animating() {
            continue;
        }
        if reader.semantic_layout.pending_viewport.is_some() {
            super::semantic_layout::tests::finish_test_viewport_reflow(reader);
            continue;
        }
        classic_geometry_frame(ctx, reader, size, time);
        return;
    }
    panic!("classic viewport did not settle: {}", state_line(reader));
}

fn classic_geometry_fixture(spread: SpreadMode) -> (DesktopReader, Section) {
    classic_geometry_fixture_with_typesetting(spread, rebook_layout::TypesettingMode::Unified)
}

fn classic_geometry_fixture_with_typesetting(
    spread: SpreadMode,
    typesetting: rebook_layout::TypesettingMode,
) -> (DesktopReader, Section) {
    let (mut reader, mut section) = chapter_book(ReadingMode::Classic);
    if spread != SpreadMode::Scroll {
        // A paragraph spanning several pages exposes source-offset drift that
        // fixtures made solely of short, unbroken paragraphs cannot detect.
        if let Block::Text(block) = &mut section.blocks[0] {
            if let Inline::Text(run) = &mut block.content[0] {
                run.text = run.text.repeat(100);
                block.source.as_mut().unwrap().end.text_offset = run.text.chars().count() as u64;
            }
        }
        let source = Arc::new(SingleSpineBook {
            book: reader.source.book().clone(),
            section: section.clone(),
        });
        reader = source_reader(source, ReadingMode::Classic, None, None);
    }
    let mut style = reader.reader.style();
    style.spread = spread;
    style.typesetting.mode = typesetting;
    let snapshot = reader.reader.set_style(style).unwrap();
    reader.apply_snapshot(snapshot, SnapshotEffects::static_content_change());
    reader.ui.sidebar_open = false;
    reader.ui.sidebar_motion = Motion::settled(0.0);
    (reader, section)
}

fn settle_paginated_geometry(
    ctx: &egui::Context,
    reader: &mut DesktopReader,
    size: egui::Vec2,
    time: &mut f64,
) {
    let before = reader.reader.paginated_text_start().unwrap().anchor;
    let old_baseline = reader.reader.current_page().source_text_baseline(&before).unwrap();
    settle_classic_geometry(ctx, reader, size, time);
    let page = reader.reader.current_page();
    let baseline = page.source_text_baseline(&before).expect("old first line must remain visible");
    let leading = page.source_text_baseline(&page.leading_source_range().unwrap()).unwrap();
    assert!(
        (baseline - leading).abs() < 1.0 && (baseline - old_baseline).abs() < 1.0,
        "{size:?} moved {before:?} from {old_baseline} to {baseline}, first line at {leading}"
    );
}

#[test]
fn classic_reflow_paginated_sidebar_and_resize_keep_the_visible_page_anchor() {
    for spread in [SpreadMode::Single, SpreadMode::Double] {
        let ctx = egui::Context::default();
        let (mut reader, _) = classic_geometry_fixture(spread);
        let mut time = 0.0;
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        let pages = reader.reader.current_reading_unit_pages().unwrap();
        let position = pages
            .iter()
            .skip(2)
            .find(|entry| {
                entry
                    .page
                    .leading_source_range()
                    .is_some_and(|range| range.start.text_offset > 0)
            })
            .expect("fixture must begin inside a paragraph")
            .position;
        let snapshot = reader.reader.set_visible_position(position).unwrap();
        reader.apply_snapshot(snapshot, SnapshotEffects::navigation());
        for _ in 0..3 {
            reader.set_sidebar_open(true);
            settle_paginated_geometry(&ctx, &mut reader, SCREEN, &mut time);
            reader.set_sidebar_open(false);
            settle_paginated_geometry(&ctx, &mut reader, SCREEN, &mut time);
            reader.toggle_assistant_panel(AssistantPanel::Chat);
            settle_paginated_geometry(&ctx, &mut reader, SCREEN, &mut time);
            reader.close_assistant_panel();
            settle_paginated_geometry(&ctx, &mut reader, SCREEN, &mut time);
            for size in [
                egui::vec2(1000.0, 650.0),
                egui::vec2(1920.0, 1080.0),
                SCREEN,
            ] {
                settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
            }
        }
    }
}

#[test]
fn classic_reflow_reopening_the_sidebar_preserves_the_first_line_and_all_page_text() {
    for spread in [SpreadMode::Single, SpreadMode::Double] {
        let ctx = egui::Context::default();
        let (mut reader, _) = classic_geometry_fixture(spread);
        let mut time = 0.0;
        // Keep the single-page case below the maximum text column width when open.
        let size = if spread == SpreadMode::Single {
            egui::vec2(950.0, 700.0)
        } else {
            SCREEN
        };
        reader.ui.sidebar_pinned = true;
        settle_classic_geometry(&ctx, &mut reader, size, &mut time);
        let wide_pages = reader.reader.current_reading_unit_pages().unwrap();
        reader.set_sidebar_open(true);
        settle_classic_geometry(&ctx, &mut reader, size, &mut time);
        let pages = reader.reader.current_reading_unit_pages().unwrap();
        let (position, narrow_start) = pages.iter().find_map(|narrow| {
            let narrow_start = narrow.page.leading_source_range()?.start;
            let wide = wide_pages.iter().find(|page| page.page.contains_source_anchor(&narrow_start))?;
            let wide_start = wide.page.leading_source_range()?.start;
            (!narrow.page.contains_source_anchor(&wide_start))
                .then_some((narrow.position, narrow_start))
        }).unwrap_or_else(|| panic!("{spread:?}: the wider layout must expose text from before a narrow page"));
        let snapshot = reader.reader.set_visible_position(position).unwrap();
        reader.apply_snapshot(snapshot, SnapshotEffects::navigation());

        reader.set_sidebar_open(false);
        settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
        let text = |pages: &[rebook_reader::ReaderSectionPage]| {
            let mut text = String::new();
            for entry in pages {
                for i in 0..entry.page.text_region_count() {
                    if let Some(bytes) = entry.page.text_region_visible_range(i) {
                        text.push_str(&entry.page.text_region_text(i).unwrap()[bytes]);
                    }
                }
            }
            text
        };
        assert_eq!(text(&reader.reader.current_reading_unit_pages().unwrap()), text(&wide_pages));

        reader.set_sidebar_open(true);
        settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
        assert_eq!(reader.reader.current_page().leading_source_range().unwrap().start, narrow_start);
        assert_eq!(text(&reader.reader.current_reading_unit_pages().unwrap()), text(&pages));

        // Navigating to a different page establishes a new reading position.
        let other = pages.iter().find(|entry| entry.position.page_index == 0).unwrap();
        let snapshot = reader.reader.set_visible_position(other.position).unwrap();
        reader.apply_snapshot(snapshot, SnapshotEffects::navigation());
        reader.set_sidebar_open(false);
        settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
    }
}

#[test]
fn classic_reflow_quote_keeps_a_right_page_selection_visible() {
    let ctx = egui::Context::default();
    let (mut reader, _) = classic_geometry_fixture(SpreadMode::Double);
    let mut time = 0.0;
    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
    let spread = reader.reader.current_spread().unwrap();
    let mut range = spread.secondary.unwrap().leading_source_range().unwrap();
    range.start.text_offset = range.end.text_offset - 32;
    reader.selection = Some(ReaderSelection {
        ranges: vec![range.clone()],
        text: "Selected near the end of the right page.".into(),
        rects: Vec::new(),
    });
    assert!(reader.quote_selection_to_chat());
    assert!(reader.selection.is_none());
    classic_geometry_frame(&ctx, &mut reader, SCREEN, &mut time);
    let viewport = reader.semantic_layout.pending_viewport.unwrap();
    let mut ordinary = reader.reader.prepare_resize_request(viewport, None).prepare().unwrap();
    let ordinary_spread = ordinary.current_spread().unwrap();
    assert!(!ordinary_spread.primary.contains_source_anchor(&range.start));
    assert!(!ordinary_spread.secondary.is_some_and(|page| page.contains_source_anchor(&range.start)));

    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
    let spread = reader.reader.current_spread().unwrap();
    let contains = |anchor: &SourceAnchor| {
        spread.primary.contains_source_anchor(anchor)
            || spread.secondary.as_ref().is_some_and(|page| page.contains_source_anchor(anchor))
    };
    assert!(contains(&range.start));
    let mut last = range.end.clone();
    last.text_offset -= 1;
    assert!(contains(&last));
    assert_eq!(reader.focused_mark.as_ref().unwrap().ranges, vec![range]);
    assert!(reader.semantic_layout.chat_selection_reflow.is_none());
    reader.close_assistant_panel();
    assert!(reader.focused_mark.is_none());
}

#[test]
fn classic_reflow_explain_keeps_the_selected_lines_inside_the_scroll_viewport() {
    let ctx = egui::Context::default();
    let (mut reader, section) = classic_geometry_fixture(SpreadMode::Scroll);
    let mut time = 0.0;
    let size = egui::vec2(1050.0, 440.0);
    settle_classic_geometry(&ctx, &mut reader, size, &mut time);
    let range = range_at(&section, "p10");
    let (_, bottom) = reader.current_scroll_layout().unwrap()
        .selected_text_bounds(std::slice::from_ref(&range)).unwrap();
    let viewport = reader.scroll_viewport.unwrap();
    let target = bottom - viewport.size.y + 8.0;
    reader.pending_keyboard_scroll_delta = viewport.offset_y - target;
    for _ in 0..12 {
        classic_geometry_frame(&ctx, &mut reader, size, &mut time);
    }
    assert!((reader.scroll_viewport.unwrap().offset_y - target).abs() < 1.5);
    reader.selection = Some(ReaderSelection {
        ranges: vec![range.clone()],
        text: "Selected near the bottom of the viewport.".into(),
        rects: Vec::new(),
    });
    reader.explain_selection();
    settle_classic_geometry(&ctx, &mut reader, size, &mut time);
    let viewport = reader.scroll_viewport.unwrap();
    let (top, bottom) = reader.current_scroll_layout().unwrap()
        .selected_text_bounds(std::slice::from_ref(&range)).unwrap();
    assert!(top >= viewport.offset_y - 1.5);
    assert!(bottom <= viewport.offset_y + viewport.size.y + 1.5);
    assert_eq!(reader.focused_mark.as_ref().unwrap().ranges, vec![range]);
    assert!(reader.semantic_layout.chat_selection_reflow.is_none());
}

fn classic_anchor_screen_y(reader: &mut DesktopReader, anchor: &FocusReflowAnchor) -> f32 {
    let viewport = reader.scroll_viewport.unwrap();
    let layout = reader.current_scroll_layout().unwrap();
    let top = if anchor.uses_baseline {
        layout.source_baseline(&anchor.range)
    } else {
        layout.source_top(&anchor.range)
    }
    .unwrap();
    top + reader.scroll_content_padding(viewport.size.y) - viewport.offset_y
}

#[test]
fn classic_reflow_scroll_sidebar_and_resize_round_trips_keep_the_reading_baseline() {
    let ctx = egui::Context::default();
    let (mut reader, section) = classic_geometry_fixture(SpreadMode::Scroll);
    let mut time = 0.0;
    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
    let top = reader
        .current_scroll_layout()
        .unwrap()
        .source_top(&range_at(&section, "p5"))
        .unwrap();
    reader.pending_keyboard_scroll_delta = reader.scroll_viewport.unwrap().offset_y - top - 60.0;
    for _ in 0..12 {
        classic_geometry_frame(&ctx, &mut reader, SCREEN, &mut time);
    }
    let anchor = reader.capture_classic_reflow_anchor().unwrap();
    for _ in 0..3 {
        reader.set_sidebar_open(true);
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        reader.set_sidebar_open(false);
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        reader.toggle_assistant_panel(AssistantPanel::Chat);
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        reader.close_assistant_panel();
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        for size in [
            egui::vec2(1000.0, 650.0),
            egui::vec2(1920.0, 1080.0),
            SCREEN,
        ] {
            settle_classic_geometry(&ctx, &mut reader, size, &mut time);
            let drift = classic_anchor_screen_y(&mut reader, &anchor) - anchor.screen_y;
            assert!(
                drift.abs() < 1.5,
                "{size:?}: original visible text drifted by {drift}"
            );
        }
    }
}

#[test]
fn classic_reflow_scroll_input_while_resize_is_pending_updates_the_reading_position() {
    let ctx = egui::Context::default();
    let (mut reader, section) = classic_geometry_fixture(SpreadMode::Scroll);
    let mut time = 0.0;
    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
    let top = reader
        .current_scroll_layout()
        .unwrap()
        .source_top(&range_at(&section, "p5"))
        .unwrap();
    reader.pending_keyboard_scroll_delta = reader.scroll_viewport.unwrap().offset_y - top - 60.0;
    for _ in 0..12 {
        classic_geometry_frame(&ctx, &mut reader, SCREEN, &mut time);
    }
    let resized = egui::vec2(1280.0, 800.0);
    classic_geometry_frame(&ctx, &mut reader, resized, &mut time);
    let before = reader.scroll_viewport.unwrap().offset_y;
    assert!(reader.semantic_layout.pending_viewport.is_some());
    reader.pending_keyboard_scroll_delta = -120.0;
    for _ in 0..12 {
        classic_geometry_frame(&ctx, &mut reader, resized, &mut time);
    }
    let after = reader.scroll_viewport.unwrap().offset_y;
    assert!(
        (after - before - 120.0).abs() < 1.5,
        "pending reflow discarded user scrolling: {before} -> {after}"
    );
    let anchor = reader.capture_classic_reflow_anchor().unwrap();
    settle_classic_geometry(&ctx, &mut reader, resized, &mut time);
    let drift = classic_anchor_screen_y(&mut reader, &anchor) - anchor.screen_y;
    assert!(
        drift.abs() < 1.5,
        "reflow restored the pre-scroll position: {drift}"
    );
}

#[test]
fn classic_reflow_drag_maximize_restore_and_dpi_reject_stale_layouts() {
    for typesetting in [
        rebook_layout::TypesettingMode::Book,
        rebook_layout::TypesettingMode::Unified,
    ] {
        for spread in [SpreadMode::Single, SpreadMode::Double, SpreadMode::Scroll] {
            let ctx = egui::Context::default();
            let (mut reader, section) =
                classic_geometry_fixture_with_typesetting(spread, typesetting);
            let mut time = 0.0;
            settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
            let scroll_anchor = if spread == SpreadMode::Scroll {
                let top = reader
                    .current_scroll_layout()
                    .unwrap()
                    .source_top(&range_at(&section, "p5"))
                    .unwrap();
                reader.pending_keyboard_scroll_delta =
                    reader.scroll_viewport.unwrap().offset_y - top - 60.0;
                for _ in 0..12 {
                    classic_geometry_frame(&ctx, &mut reader, SCREEN, &mut time);
                }
                Some(reader.capture_classic_reflow_anchor().unwrap())
            } else {
                let pages = reader.reader.current_reading_unit_pages().unwrap();
                let snapshot = reader
                    .reader
                    .set_visible_position(pages[2].position)
                    .unwrap();
                reader.apply_snapshot(snapshot, SnapshotEffects::navigation());
                None
            };
            let installed = reader.reader.viewport();
            let mut last_size = SCREEN;
            // Live drag events coalesce without compiling/replacing the body.
            for step in 1..=8 {
                last_size = SCREEN - egui::vec2(step as f32 * 15.0, step as f32 * 10.0);
                classic_geometry_frame(&ctx, &mut reader, last_size, &mut time);
                assert_eq!(reader.reader.viewport(), installed);
                if let Some(anchor) = &scroll_anchor {
                    assert!(
                        (classic_anchor_screen_y(&mut reader, anchor) - anchor.screen_y).abs()
                            < 1.5
                    );
                }
            }
            let target = reader.semantic_layout.pending_viewport.unwrap();
            let prepared = super::semantic_layout::tests::TestViewportReflow::prepare(&mut reader);
            reader.resize_canvas(0.0, 0.0, 1.0); // Minimize must not discard the pending reading position.
            assert_eq!(reader.semantic_layout.pending_viewport, Some(target));
            last_size -= egui::vec2(20.0, 10.0);
            classic_geometry_frame(&ctx, &mut reader, last_size, &mut time);
            assert!(!prepared.adopt(&mut reader));
            assert_eq!(
                reader.reader.viewport(),
                installed,
                "stale drag result must not replace the visible body"
            );
            for size in [last_size, egui::vec2(1920.0, 1080.0), SCREEN] {
                if let Some(anchor) = &scroll_anchor {
                    settle_classic_geometry(&ctx, &mut reader, size, &mut time);
                    assert!(
                        (classic_anchor_screen_y(&mut reader, anchor) - anchor.screen_y).abs()
                            < 1.5,
                        "{spread:?}, {typesetting:?}, {size:?}"
                    );
                } else {
                    settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
                }
            }
            for scale in [2.0, 1.0] {
                ctx.set_pixels_per_point(scale);
                if let Some(anchor) = &scroll_anchor {
                    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
                    let drift = classic_anchor_screen_y(&mut reader, anchor) - anchor.screen_y;
                    assert!(drift.abs() < 1.5, "DPI scale={scale}, {spread:?}, {typesetting:?}, drift={drift}, original={:?}, captured={:?}", anchor.range, reader.capture_classic_reflow_anchor().map(|anchor| anchor.range));
                } else {
                    settle_paginated_geometry(&ctx, &mut reader, SCREEN, &mut time);
                }
                assert_eq!(reader.reader.viewport().raster_scale, scale);
            }
        }
    }
}

#[test]
fn classic_reflow_pagination_follows_new_navigation_instead_of_the_old_resize_anchor() {
    for spread in [SpreadMode::Single, SpreadMode::Double] {
        let ctx = egui::Context::default();
        let (mut reader, _) = classic_geometry_fixture(spread);
        let mut time = 0.0;
        settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
        let pages = reader.reader.current_reading_unit_pages().unwrap();
        let snapshot = reader
            .reader
            .set_visible_position(pages[2].position)
            .unwrap();
        reader.apply_snapshot(snapshot, SnapshotEffects::navigation());
        let smaller = egui::vec2(1000.0, 650.0);
        settle_classic_geometry(&ctx, &mut reader, smaller, &mut time);
        let result = reader.reader.turn_page(PageDirection::Next).unwrap();
        reader.apply_snapshot(result.snapshot, SnapshotEffects::navigation());
        for size in [SCREEN, smaller, SCREEN] {
            settle_paginated_geometry(&ctx, &mut reader, size, &mut time);
        }
    }
}

#[test]
fn classic_reflow_scroll_preview_obeys_bottom_bounds_when_the_window_grows() {
    let ctx = egui::Context::default();
    let (mut reader, _) = classic_geometry_fixture(SpreadMode::Scroll);
    let mut time = 0.0;
    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
    let viewport = reader.scroll_viewport.unwrap();
    let maximum =
        (reader.current_scroll_layout().unwrap().content_height - viewport.size.y).max(0.0);
    reader.pending_keyboard_scroll_delta = viewport.offset_y - maximum + 2.0;
    for _ in 0..12 {
        classic_geometry_frame(&ctx, &mut reader, SCREEN, &mut time);
    }
    let taller = egui::vec2(SCREEN.x, SCREEN.y + 200.0);
    for _ in 0..3 {
        classic_geometry_frame(&ctx, &mut reader, taller, &mut time);
        let viewport = reader.scroll_viewport.unwrap();
        let content = reader.current_scroll_layout().unwrap().content_height;
        assert!(
            viewport.offset_y <= (content - viewport.size.y).max(0.0) + 0.5,
            "preview exceeds classic content bounds"
        );
    }
    settle_classic_geometry(&ctx, &mut reader, taller, &mut time);
    settle_classic_geometry(&ctx, &mut reader, SCREEN, &mut time);
}

fn state_line(reader: &DesktopReader) -> String {
    let visible = visible_nodes(reader);
    format!(
        "shown={:?} unit={:?} location={:?} layout_unit={:?} offset={:?} progress={:?} visible={:?}",
        shown_node(reader),
        reader
            .focus_units
            .get(reader.focus_unit_index)
            .map(|unit| format!("{}..{}", unit.range.start.node, unit.range.end.node)),
        reader.reader.location(),
        reader
            .scroll_section
            .as_ref()
            .map(|layout| layout.reading_unit_index),
        reader.scroll_viewport.map(|viewport| viewport.offset_y),
        reader
            .progress_source_range()
            .map(|range| range.start.node.clone()),
        visible.first().zip(visible.last()),
    )
}
