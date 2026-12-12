//! Shared composition order. Translation keeps original source identities;
//! semantic layout and paragraph structure operate on the translated view.
use crate::plugins::{
    ParagraphStructureSource, PluginSettings, RewriteBookSource, TranslationBookSource,
    semantic_layout::SemanticLayoutSource,
};
use rebook_publication::{BookSource, RenditionLayout};
use std::sync::Arc;

/// Equally spaced slider stops for body text on all platforms.
pub const FONT_SIZES: [f32; 12] = [
    16.0, 17.0, 18.0, 19.0, 20.0, 22.0, 24.0, 27.0, 30.0, 33.0, 36.0, 40.0,
];

/// Map legacy preferences to the nearest stop, rounding ties up.
pub fn font_size_index(size: f32) -> usize {
    let size = if size.is_finite() { size } else { 20.0 };
    FONT_SIZES
        .windows(2)
        .position(|pair| size < (pair[0] + pair[1]) * 0.5)
        .unwrap_or(FONT_SIZES.len() - 1)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct BookReadingPrefs {
    #[serde(default)]
    translation_enabled: bool,
}

fn book_prefs_path(root: &std::path::Path, book_id: &str) -> std::path::PathBuf {
    root.join("book-prefs")
        .join(format!("{}.json", crate::persistence::safe_book_id(book_id)))
}

pub fn load_book_translation_enabled(root: &std::path::Path, book_id: &str) -> bool {
    std::fs::read(book_prefs_path(root, book_id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BookReadingPrefs>(&bytes).ok())
        .is_some_and(|prefs| prefs.translation_enabled)
}

pub fn save_book_translation_enabled(
    root: &std::path::Path,
    book_id: &str,
    enabled: bool,
) -> std::io::Result<()> {
    crate::persistence::write_json_atomic(
        &book_prefs_path(root, book_id),
        &BookReadingPrefs {
            translation_enabled: enabled,
        },
    )
}

/// Focus presentation never changes the saved classic layout preference.
pub fn effective_typesetting(
    focus: bool,
    configured: &rebook_layout::ReaderTypesetting,
) -> rebook_layout::ReaderTypesetting {
    if focus {
        rebook_layout::ReaderTypesetting::unified()
    } else {
        configured.clone()
    }
}

/// Change presentation without losing the reader's spacing preferences.
pub fn typesetting(
    profile: &rebook_layout::ReaderTypesetting,
    mode: rebook_layout::TypesettingMode,
) -> rebook_layout::ReaderTypesetting {
    let mut profile = profile.clone();
    profile.mode = mode;
    profile.line_break_strategy = if mode == rebook_layout::TypesettingMode::Unified {
        rebook_layout::LineBreakStrategy::Optimized
    } else {
        rebook_layout::LineBreakStrategy::Greedy
    };
    profile
}

pub fn note_style(reader: &rebook_layout::ReaderStyle, size: f32) -> rebook_layout::ReaderStyle {
    let mut style = reader.clone();
    style.typography.font_size = size;
    style.typography.minimum_font_size = size;
    style.horizontal_margin = 2.0;
    style.minimum_horizontal_margin = 0.0;
    style.minimum_content_width = 0.0;
    style.top_margin = 0.0;
    style.bottom_margin = 0.0;
    style.spread = rebook_layout::SpreadMode::Single;
    style.focus_footnote_icons = false;
    style.website_icons = reader.typesetting.mode == rebook_layout::TypesettingMode::Unified;
    style.typesetting.mode = rebook_layout::TypesettingMode::Book;
    style.typesetting.line_break_strategy = rebook_layout::LineBreakStrategy::Optimized;
    style
}

/// Parse native note markup through the shared HTML IR and reading renderer.
/// Math is kept semantic; authored markup never executes HTML or fetches URLs.
pub fn note_section(
    markup: &str,
    descriptor: &rebook_publication::SpineItem,
) -> Result<rebook_publication::Section, String> {
    use pulldown_cmark::{Event, Options, Parser, html};
    let strong = crate::chat_markdown::normalize_loose_strong_delimiters(markup);
    let normalized = crate::chat_markdown::normalize_math_delimiters(&strong);
    let events = Parser::new_ext(
        &normalized,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_MATH,
    )
    .map(|event| match event {
        math @ (Event::InlineMath(_) | Event::DisplayMath(_)) => {
            let display = matches!(math, Event::DisplayMath(_));
            let (Event::InlineMath(latex) | Event::DisplayMath(latex)) = math else {
                unreachable!()
            };
            let escaped = latex
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            Event::InlineHtml(
                format!(
                    "<span class=\"math{}\">{escaped}</span>",
                    if display { " math-display" } else { "" }
                )
                .into(),
            )
        }
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        other => other,
    });
    let mut body = String::new();
    html::push_html(&mut body, events);
    rebook_html::parse_section(
        &format!("<html xmlns=\"http://www.w3.org/1999/xhtml\"><head/><body>{body}</body></html>"),
        descriptor,
        |_| None,
    )
    .map_err(|e| e.to_string())
}

pub struct ReadingPipeline {
    pub rewrite: Arc<RewriteBookSource>,
    pub translation: Arc<TranslationBookSource>,
    pub semantic: Arc<SemanticLayoutSource>,
    pub structure: Arc<ParagraphStructureSource>,
}
impl ReadingPipeline {
    pub fn new(
        original: Arc<dyn BookSource>,
        book_id: &str,
        settings: &PluginSettings,
        fonts: Arc<[peniko::Blob<u8>]>,
    ) -> Self {
        let fixed = original.book().metadata.layout == RenditionLayout::PrePaginated;
        let rewrite = Arc::new(RewriteBookSource::new(original));
        let translation = Arc::new(if fixed {
            TranslationBookSource::new_fixed_page(rewrite.clone(), settings.translation_mode)
        } else {
            TranslationBookSource::new(rewrite.clone(), settings.translation_mode)
        });
        let semantic = Arc::new(SemanticLayoutSource::with_fonts(
            translation.clone(),
            rewrite.clone(),
            fonts,
        ));
        if !fixed {
            semantic.configure(
                &crate::plugins::pdf_native::cache_identity(book_id, rewrite.as_ref()),
                settings,
            );
        }
        let structure = Arc::new(ParagraphStructureSource::new(semantic.clone()));
        Self {
            rewrite,
            translation,
            semantic,
            structure,
        }
    }
}

/// A popup retains only its selected IR and delegates resources/semantic notes.
/// It does not create or persist a second reading position for the book.
pub struct FragmentSource {
    parent: Arc<dyn BookSource>,
    book: rebook_publication::Book,
    section: rebook_publication::Section,
}
impl FragmentSource {
    pub fn new(parent: Arc<dyn BookSource>, section: rebook_publication::Section) -> Arc<Self> {
        Self::with_origin(parent, section, None)
    }
    pub fn with_origin(
        parent: Arc<dyn BookSource>,
        mut section: rebook_publication::Section,
        origin: Option<&rebook_publication::SourceRange>,
    ) -> Arc<Self> {
        let mut book = parent.book().clone();
        book.metadata.layout = rebook_publication::RenditionLayout::Reflowable;
        book.sections = vec![rebook_publication::SpineItem {
            id: section.id.clone(),
            href: section.href.clone(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: vec![],
        }];
        book.table_of_contents.clear();
        for text in section
            .blocks
            .iter_mut()
            .flat_map(rebook_publication::Block::text_blocks_mut)
        {
            parent.prepare_media_references(&mut text.content, origin.or(text.source.as_ref()));
        }
        Arc::new(Self {
            parent,
            book,
            section,
        })
    }
}
impl BookSource for FragmentSource {
    fn book(&self) -> &rebook_publication::Book {
        &self.book
    }
    fn inner_source(&self) -> Option<&dyn BookSource> {
        Some(self.parent.as_ref())
    }
    fn parse_section(
        &self,
        index: usize,
    ) -> Result<rebook_publication::Section, rebook_publication::PublicationError> {
        if index != 0 {
            return Err(rebook_publication::PublicationError::ResourceNotFound(
                index.to_string(),
            ));
        }
        Ok(self.section.clone())
    }
    fn resource(
        &self,
        href: &rebook_publication::PublicationUrl,
    ) -> Result<rebook_publication::Resource, rebook_publication::PublicationError> {
        self.parent.resource(href)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebook_layout::*;

    #[test]
    fn reading_font_sizes_survive_layout_and_migrate_legacy_preferences() {
        for (index, font_size) in FONT_SIZES.into_iter().enumerate() {
            let mut typography = ReaderTypography {
                font_size,
                ..ReaderTypography::default()
            };
            typography.normalize();
            assert_eq!(typography.font_size, font_size);
            assert_eq!(font_size_index(font_size), index);
        }
        for (old, expected) in [
            (12.0, 16.0), (23.0, 24.0), (26.0, 27.0), (28.0, 27.0),
            (32.0, 33.0), (34.0, 33.0), (38.0, 40.0), (48.0, 40.0), (f32::NAN, 20.0),
        ] {
            assert_eq!(FONT_SIZES[font_size_index(old)], expected);
        }
    }

    #[test]
    #[ignore = "requires TORTO_TOC_PIPELINE_BOOK pointing to The Algorithm Design Manual; no model calls"]
    fn local_translated_pipeline_keeps_authored_toc_recovery() {
        let publication = rebook_formats::open_file_for_reading(
            std::env::var_os("TORTO_TOC_PIPELINE_BOOK").unwrap(),
            None,
        )
        .unwrap();
        let source = publication.source();
        let original = source.parse_section(0).unwrap();
        let block = original.blocks.iter().position(|b| matches!(b,rebook_publication::Block::Text(t) if t.kind.is_heading() && t.content.iter().flat_map(rebook_publication::Inline::text_runs).map(|r|r.text.as_str()).collect::<String>()=="Preface")).unwrap();
        let pipeline = ReadingPipeline::new(
            source.clone(),
            &format!("toc-pipeline-test-{}", uuid::Uuid::new_v4()),
            &PluginSettings::default(),
            Arc::default(),
        );
        pipeline
            .translation
            .set_target_language("简体中文")
            .unwrap();
        pipeline
            .translation
            .store_batch(
                0,
                &[crate::plugins::BlockTranslation {
                    block_index: block,
                    segment_index: None,
                    text: "前言".into(),
                }],
            )
            .unwrap();
        pipeline.translation.set_enabled(true).unwrap();
        let visible = pipeline.structure.parse_section(0).unwrap();
        assert!(visible.blocks[block].text_blocks().any(|t| {
            t.content
                .iter()
                .flat_map(rebook_publication::Inline::text_runs)
                .any(|r| r.text == "前言")
        }));
        assert_eq!(
            pipeline.structure.navigation_section(0).unwrap().unwrap(),
            original
        );
        let mut reader = rebook_reader::ReaderSession::open(
            pipeline.structure,
            LayoutViewport::new(800, 600).unwrap(),
            ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                ..Default::default()
            },
        )
        .unwrap();
        reader.go_to_toc("2").unwrap();
        assert_eq!(reader.source_anchor_for_toc("2").unwrap().node, "n24");
        assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("2"));
        reader
            .go_to_adjacent_reading_unit(rebook_reader::PageDirection::Next)
            .unwrap();
        assert_eq!(reader.snapshot().active_toc_id.as_deref(), Some("3"));
    }
    #[test]
    fn unified_composition_and_notes_inherit_the_reading_profile() {
        let mut reader = ReaderStyle::default();
        reader.typography.monospace_font = "Reader mono".into();
        reader.typography.font_weight = 575;
        reader.typesetting.body_line_height = 1.7;
        let unified = typesetting(&reader.typesetting, TypesettingMode::Unified);
        assert_eq!(unified.line_break_strategy, LineBreakStrategy::Optimized);
        assert_eq!(
            unified.body_line_height,
            reader.typesetting.body_line_height
        );
        assert_eq!(
            typesetting(&unified, TypesettingMode::Book).line_break_strategy,
            LineBreakStrategy::Greedy
        );
        reader.typesetting = unified;
        let note = note_style(&reader, 23.0);
        assert_eq!(note.typography.monospace_font, "Reader mono");
        assert_eq!(note.typography.font_weight, 575);
        assert_eq!(note.typography.font_size, 23.0);
        assert_eq!(note.minimum_content_width, 0.0);
        assert_eq!(
            note.typesetting.line_break_strategy,
            LineBreakStrategy::Optimized
        );
        assert_eq!(note.spread, SpreadMode::Single);
        assert!(note.website_icons);
    }
}
