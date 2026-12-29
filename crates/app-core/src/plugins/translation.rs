use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rebook_publication::{
    Block, BlockStyle, Book, BookSource, FigureBlock, FixedPageTextLayer, FixedPageTextRect,
    FixedPageTextReplacement, FixedPageTextReplacementSegment, Inline, InlineRole, LinkRole,
    NoteBlock, PublicationError, PublicationUrl, RenditionLayout, Resource, Section, SourceRange,
    TextBaseline, TextBlock, TextBlockKind, TextLanguage, TextRun, TextStyle,
};

use super::TranslationMode;
mod diagnostics;
mod image_tags;
#[cfg(test)]
use super::search::text_block_text;

const MATH_PLACEHOLDER_PREFIX: &str = "<t-math-";
const MATH_PLACEHOLDER_SUFFIX: &str = "/>";
const IMAGE_PLACEHOLDER_PREFIX: &str = "<t-img-";

#[cfg(test)]
#[path = "translation/inline_images_tests.rs"]
mod inline_images_tests;

// Normalize old cached protocol tags on read; newly generated requests use t-.
fn normalize_legacy_placeholder_tags(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("<torto-")
        || text.contains("</torto-")
        || text.contains("<t-image-")
        || text.contains("</t-image-")
    {
        std::borrow::Cow::Owned(
            text.replace("<torto-", "<t-")
                .replace("</torto-", "</t-")
                .replace("<t-image-", "<t-img-")
                .replace("</t-image-", "</t-img-"),
        )
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationBlockInput {
    pub block_index: usize,
    pub segment_index: Option<usize>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockTranslation {
    pub block_index: usize,
    pub segment_index: Option<usize>,
    pub text: String,
}

pub fn prepare_translation_inputs(
    section: &Section,
    fixed_page: bool,
) -> Vec<(TranslationBlockInput, SourceRange)> {
    translatable_blocks(section, fixed_page)
        .into_iter()
        .filter_map(|input| {
            let range = translation_input_source_range(
                section.blocks.get(input.block_index)?,
                input.segment_index,
            )?
            .clone();
            Some((input, range))
        })
        .collect()
}

#[derive(Default)]
struct StoredBlockTranslation {
    whole: Option<String>,
    segments: HashMap<usize, String>,
}

impl StoredBlockTranslation {
    fn matches_input(&self, input: &TranslationBlockInput) -> bool {
        input
            .segment_index
            .map_or_else(
                || self.whole.as_deref(),
                |segment| self.segments.get(&segment).map(String::as_str),
            )
            .is_some_and(|text| {
                validate_translation_image_placeholders(&input.text, text).is_ok()
                    && validate_translation_footnotes(&input.text, text).is_ok()
            })
    }
}

#[derive(Default)]
struct TranslationState {
    prepared_inputs: HashMap<(usize, usize), (Block, Block)>,
    target_writing_system: rebook_publication::WritingSystem,
    enabled: bool,
    mode: TranslationMode,
    sections: HashMap<usize, HashMap<usize, StoredBlockTranslation>>,
}

/// An in-memory view of a publication that overlays translated text blocks.
/// The canonical source remains unchanged, so translation can be toggled off
/// without reopening the book.
pub struct TranslationBookSource {
    inner: Arc<dyn BookSource>,
    fixed_page_replacement_only: AtomicBool,
    prepared_revision: AtomicU64,
    state: RwLock<TranslationState>,
}

impl TranslationBookSource {
    pub fn prepared_revision(&self) -> u64 {
        self.prepared_revision.load(Ordering::Relaxed)
    }

    pub fn inputs_for_ranges(
        inputs: &[(TranslationBlockInput, SourceRange)],
        ranges: &[SourceRange],
    ) -> Vec<(TranslationBlockInput, SourceRange)> {
        inputs
            .iter()
            .filter(|(_, source)| {
                ranges
                    .iter()
                    .any(|range| source_range_nodes_overlap(source, range))
            })
            .cloned()
            .collect()
    }
    pub fn untranslated_prepared(
        &self,
        index: usize,
        prepared: &[(TranslationBlockInput, SourceRange)],
        ranges: &[SourceRange],
    ) -> Result<Vec<TranslationBlockInput>, String> {
        let state = self
            .state
            .read()
            .map_err(|_| "translation state lock poisoned".to_owned())?;
        let stored = state.sections.get(&index);
        Ok(prepared
            .iter()
            .filter(|(input, source)| {
                ranges
                    .iter()
                    .any(|range| source_range_nodes_overlap(source, range))
                    && !stored
                        .and_then(|entries| entries.get(&input.block_index))
                        .is_some_and(|value| value.matches_input(input))
            })
            .map(|(input, _)| input.clone())
            .collect())
    }
    pub fn set_target_language(&self, language: &str) -> Result<(), String> {
        let tag = match language.trim().to_lowercase().as_str() {
            "simplified chinese"
            | "traditional chinese"
            | "chinese"
            | "简体中文"
            | "繁體中文"
            | "繁体中文" => "zh",
            "japanese" | "日语" | "日本語" => "ja",
            "korean" | "韩语" | "한국어" => "ko",
            "english" => "en",
            "french" => "fr",
            "german" => "de",
            "spanish" => "es",
            "portuguese" => "pt",
            "italian" => "it",
            _ => language,
        };
        let system = rebook_publication::Metadata {
            languages: vec![tag.to_owned()],
            ..Default::default()
        }
        .writing_system();
        self.state
            .write()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?
            .target_writing_system = system;
        Ok(())
    }
    pub fn new(inner: Arc<dyn BookSource>, mode: TranslationMode) -> Self {
        let fixed_page_replacement_only =
            inner.book().metadata.layout == RenditionLayout::PrePaginated;
        Self::with_fixed_page_policy(inner, mode, fixed_page_replacement_only)
    }

    pub fn new_fixed_page(inner: Arc<dyn BookSource>, mode: TranslationMode) -> Self {
        Self::with_fixed_page_policy(inner, mode, true)
    }

    fn with_fixed_page_policy(
        inner: Arc<dyn BookSource>,
        mode: TranslationMode,
        fixed_page_replacement_only: bool,
    ) -> Self {
        let mode = normalized_translation_mode(fixed_page_replacement_only, mode);
        Self {
            inner,
            fixed_page_replacement_only: AtomicBool::new(fixed_page_replacement_only),
            prepared_revision: AtomicU64::new(0),
            state: RwLock::new(TranslationState {
                mode,
                ..TranslationState::default()
            }),
        }
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.state
            .write()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?
            .enabled = enabled;
        Ok(())
    }

    pub fn set_mode(&self, mode: TranslationMode) -> Result<(), String> {
        let mode = normalized_translation_mode(self.fixed_page_replacement_only(), mode);
        self.state
            .write()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?
            .mode = mode;
        Ok(())
    }

    pub fn set_fixed_page_replacement_only(&self, fixed_page: bool) {
        self.fixed_page_replacement_only
            .store(fixed_page, Ordering::Release);
    }

    fn fixed_page_replacement_only(&self) -> bool {
        self.fixed_page_replacement_only.load(Ordering::Acquire)
    }

    // Footnote IDs refer to inline positions in the exact request input. Citation
    // decoration can split runs and shift those IDs even when no math is present.
    pub fn remember_translation_input(
        &self,
        section: usize,
        index: usize,
        raw: &Block,
        prepared: &Block,
    ) {
        if let Ok(mut state) = self.state.write() {
            let changed = if raw != prepared {
                if state.prepared_inputs.get(&(section, index)).is_some_and(
                    |(old_raw, old_prepared)| old_raw == raw && old_prepared == prepared,
                ) {
                    return;
                }
                if matches!((raw, prepared), (Block::Image(_), Block::Table(_)))
                    || matches!((raw, prepared), (Block::Figure(a), Block::Figure(b)) if a.body.iter().all(|b| !matches!(b, Block::Table(_))) && b.body.iter().any(|b| matches!(b, Block::Table(_))))
                {
                    if let Some(stored) = state.sections.get_mut(&section) {
                        stored.remove(&index);
                    }
                }
                state
                    .prepared_inputs
                    .insert((section, index), (raw.clone(), prepared.clone()));
                true
            } else {
                state.prepared_inputs.remove(&(section, index)).is_some()
            };
            // New requests publish via store_batch/commit_together. Only repairing
            // an already cached translation needs an additional reader reflow.
            if changed
                && state
                    .sections
                    .get(&section)
                    .is_some_and(|entries| entries.contains_key(&index))
            {
                self.prepared_revision.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut state = self
            .state
            .write()
            .map_err(|_| "Translation state poisoned".to_owned())?;
        state.sections.clear();
        if !state.prepared_inputs.is_empty() {
            self.prepared_revision.fetch_add(1, Ordering::Relaxed);
        }
        state.prepared_inputs.clear();
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn translatable_blocks(
        &self,
        section_index: usize,
    ) -> Result<Vec<TranslationBlockInput>, String> {
        let section = self
            .inner
            .parse_section(section_index)
            .map_err(|error| format!("解析第 {} 节失败：{error}", section_index + 1))?;
        Ok(translatable_blocks(
            &section,
            self.fixed_page_replacement_only(),
        ))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn untranslated_blocks_for_ranges(
        &self,
        section_index: usize,
        visible_ranges: &[SourceRange],
    ) -> Result<Vec<TranslationBlockInput>, String> {
        let section = self
            .inner
            .parse_section(section_index)
            .map_err(|error| format!("解析第 {} 节失败：{error}", section_index + 1))?;
        let state = self
            .state
            .read()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?;
        let stored = state.sections.get(&section_index);
        Ok(
            translatable_blocks(&section, self.fixed_page_replacement_only())
                .into_iter()
                .filter(|input| {
                    section
                        .blocks
                        .get(input.block_index)
                        .and_then(|block| {
                            translation_input_source_range(block, input.segment_index)
                        })
                        .is_some_and(|source| {
                            visible_ranges
                                .iter()
                                .any(|visible| source_range_nodes_overlap(source, visible))
                        })
                        && !stored.is_some_and(|translations| {
                            translations
                                .get(&input.block_index)
                                .is_some_and(|translation| translation.matches_input(input))
                        })
                })
                .collect(),
        )
    }

    pub fn store_batch(
        &self,
        section_index: usize,
        translations: &[BlockTranslation],
    ) -> Result<(), String> {
        let mut state = self
            .state
            .write()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?;
        let values = state.sections.entry(section_index).or_default();
        merge_translations(values, translations);
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn store_section(
        &self,
        section_index: usize,
        translations: &[BlockTranslation],
    ) -> Result<(), String> {
        let mut values = HashMap::<usize, StoredBlockTranslation>::new();
        merge_translations(&mut values, translations);
        self.state
            .write()
            .map_err(|_| "正文翻译状态已损坏".to_owned())?
            .sections
            .insert(section_index, values);
        Ok(())
    }
}

fn prepared_input_matches(block: &Block, translation: &StoredBlockTranslation) -> bool {
    let mut block = block.clone();
    let whole = matches!(block, Block::Text(_));
    let mut valid = true;
    visit_note_text_blocks_mut(&mut block, &mut 0, &mut |index, text| {
        if let Some(translated) = if whole {
            translation.whole.as_ref()
        } else {
            translation.segments.get(&index)
        } {
            let source = translation_text(text);
            valid &= validate_translation_math_placeholders(&source, translated).is_ok()
                && validate_translation_image_placeholders(&source, translated).is_ok()
                && validate_translation_footnotes(&source, translated).is_ok()
                && validate_translation_websites(&source, translated).is_ok()
                && validate_translation_citations(&source, translated).is_ok();
        }
    });
    valid
}

fn translatable_blocks(section: &Section, is_pdf: bool) -> Vec<TranslationBlockInput> {
    let mut blocks = Vec::new();
    for (block_index, block) in section.blocks.iter().enumerate() {
        match block {
            Block::Text(block) => {
                // Fixed XHTML already owns its geometry. Sending publisher
                // scale factors per word needlessly inflates the model input.
                let mut normalized;
                let block = if is_pdf
                    && block
                        .content
                        .iter()
                        .flat_map(Inline::text_runs)
                        .any(|run| translation_size_scale(run.style).is_some())
                {
                    normalized = block.clone();
                    for inline in &mut normalized.content {
                        if let Inline::Text(run) = inline {
                            run.style.inline_size_scale = None;
                            run.style.keyword_size_scale = None;
                        }
                    }
                    &normalized
                } else {
                    block
                };
                if let Some(text) = translatable_text(block) {
                    blocks.push(TranslationBlockInput {
                        block_index,
                        segment_index: None,
                        text,
                    });
                }
            }
            Block::Quote(quote) => {
                blocks.extend(
                    quote
                        .body
                        .iter()
                        .chain(quote.attribution.iter())
                        .enumerate()
                        .filter_map(|(segment_index, block)| {
                            translatable_text(block).map(|text| TranslationBlockInput {
                                block_index,
                                segment_index: Some(segment_index),
                                text,
                            })
                        }),
                );
            }
            Block::Image(image) if is_pdf => {
                let Some(layer) = image.text_layer.as_ref() else {
                    continue;
                };
                blocks.extend(
                    fixed_page_text_groups(layer)
                        .into_iter()
                        .filter(|segment| fixed_page_group_is_translatable(&segment.text))
                        .map(|segment| TranslationBlockInput {
                            block_index,
                            segment_index: Some(segment.index),
                            text: segment.text,
                        }),
                );
            }
            Block::Image(image) => {
                let text = image
                    .text_layer
                    .as_ref()
                    .map(|layer| layer.text.clone())
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    blocks.push(TranslationBlockInput {
                        block_index,
                        segment_index: None,
                        text,
                    });
                }
            }
            Block::Table(table) => {
                blocks.extend(
                    table
                        .text_blocks()
                        .enumerate()
                        .filter_map(|(cell_index, cell)| {
                            translatable_text(cell).map(|text| TranslationBlockInput {
                                block_index,
                                segment_index: Some(cell_index),
                                text,
                            })
                        }),
                );
            }
            Block::Figure(figure) => {
                blocks.extend(figure.text_blocks().enumerate().filter_map(
                    |(caption_index, caption)| {
                        translatable_text(caption).map(|text| TranslationBlockInput {
                            block_index,
                            segment_index: Some(caption_index),
                            text,
                        })
                    },
                ));
            }
            Block::Note(note) => {
                let mut segment_index = 0;
                for child in &note.blocks {
                    visit_note_text_blocks(child, &mut segment_index, &mut |index, text_block| {
                        if let Some(text) = translatable_text(text_block) {
                            blocks.push(TranslationBlockInput {
                                block_index,
                                segment_index: Some(index),
                                text,
                            });
                        }
                    });
                }
            }
            Block::Separator(_) | Block::LineBreak | Block::PageBreak => {}
        }
    }
    blocks
}

fn visit_note_text_blocks(
    block: &Block,
    segment_index: &mut usize,
    visit: &mut impl FnMut(usize, &TextBlock),
) {
    match block {
        Block::Text(text) => {
            visit(*segment_index, text);
            *segment_index += 1;
        }
        Block::Quote(quote) => {
            for text in &quote.body {
                visit(*segment_index, text);
                *segment_index += 1;
            }
            if let Some(text) = &quote.attribution {
                visit(*segment_index, text);
                *segment_index += 1;
            }
        }
        Block::Table(table) => {
            for text in table.text_blocks() {
                visit(*segment_index, text);
                *segment_index += 1;
            }
        }
        Block::Figure(figure) => {
            for caption in figure.text_blocks() {
                visit(*segment_index, caption);
                *segment_index += 1;
            }
        }
        Block::Note(note) => {
            for child in &note.blocks {
                visit_note_text_blocks(child, segment_index, visit);
            }
        }
        Block::Image(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => {}
    }
}

fn visit_note_text_blocks_mut(
    block: &mut Block,
    segment_index: &mut usize,
    visit: &mut impl FnMut(usize, &mut TextBlock),
) {
    match block {
        Block::Text(text) => {
            visit(*segment_index, text);
            *segment_index += 1;
        }
        Block::Quote(quote) => {
            for text in &mut quote.body {
                visit(*segment_index, text);
                *segment_index += 1;
            }
            if let Some(text) = &mut quote.attribution {
                visit(*segment_index, text);
                *segment_index += 1;
            }
        }
        Block::Table(table) => {
            for text in table.text_blocks_mut() {
                visit(*segment_index, text);
                *segment_index += 1;
            }
        }
        Block::Figure(figure) => {
            for caption in figure.text_blocks_mut() {
                visit(*segment_index, caption);
                *segment_index += 1;
            }
        }
        Block::Note(note) => {
            for child in &mut note.blocks {
                visit_note_text_blocks_mut(child, segment_index, visit);
            }
        }
        Block::Image(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => {}
    }
}

fn note_text_source_range_at(note: &NoteBlock, target_index: usize) -> Option<&SourceRange> {
    fn find_in_block<'a>(
        block: &'a Block,
        target_index: usize,
        segment_index: &mut usize,
    ) -> Option<&'a SourceRange> {
        let mut find_text = |text: &'a TextBlock| {
            let found = (*segment_index == target_index)
                .then_some(text.source.as_ref())
                .flatten();
            *segment_index += 1;
            found
        };
        match block {
            Block::Text(text) => find_text(text),
            Block::Quote(quote) => {
                for text in quote.body.iter().chain(quote.attribution.iter()) {
                    if let Some(range) = find_text(text) {
                        return Some(range);
                    }
                }
                None
            }
            Block::Table(table) => {
                for text in table.text_blocks() {
                    if let Some(range) = find_text(text) {
                        return Some(range);
                    }
                }
                None
            }
            Block::Figure(figure) => {
                for caption in figure.text_blocks() {
                    if let Some(range) = find_text(caption) {
                        return Some(range);
                    }
                }
                None
            }
            Block::Note(note) => {
                for child in &note.blocks {
                    if let Some(range) = find_in_block(child, target_index, segment_index) {
                        return Some(range);
                    }
                }
                None
            }
            Block::Image(_) | Block::Separator(_) | Block::LineBreak | Block::PageBreak => None,
        }
    }

    let mut segment_index = 0;
    note.blocks
        .iter()
        .find_map(|block| find_in_block(block, target_index, &mut segment_index))
}

fn merge_translations(
    values: &mut HashMap<usize, StoredBlockTranslation>,
    translations: &[BlockTranslation],
) {
    for translation in translations
        .iter()
        .filter(|translation| !translation.text.trim().is_empty())
    {
        let stored = values.entry(translation.block_index).or_default();
        if let Some(segment_index) = translation.segment_index {
            stored
                .segments
                .insert(segment_index, translation.text.clone());
        } else {
            stored.whole = Some(translation.text.clone());
        }
    }
}

fn block_source_range(block: &Block) -> Option<&SourceRange> {
    match block {
        Block::Text(block) => block.source.as_ref(),
        Block::Quote(block) => block.source.as_ref(),
        Block::Table(block) => block.source.as_ref(),
        Block::Image(block) => block.source.as_ref(),
        Block::Figure(block) => block.source.as_ref(),
        Block::Note(block) => block.source.as_ref(),
        Block::Separator(_) | Block::LineBreak | Block::PageBreak => None,
    }
}

fn translation_input_source_range(
    block: &Block,
    segment_index: Option<usize>,
) -> Option<&SourceRange> {
    if let (Block::Note(note), Some(target_index)) = (block, segment_index) {
        return note_text_source_range_at(note, target_index).or(note.source.as_ref());
    }
    if let (Block::Table(table), Some(segment_index)) = (block, segment_index) {
        return table
            .text_blocks()
            .nth(segment_index)
            .and_then(|text| text.source.as_ref());
    }
    if let (Block::Figure(figure), Some(segment_index)) = (block, segment_index) {
        return figure
            .text_blocks()
            .nth(segment_index)
            .and_then(|caption| caption.source.as_ref())
            .or(figure.source.as_ref());
    }
    if let (Block::Quote(quote), Some(segment_index)) = (block, segment_index) {
        return quote
            .body
            .iter()
            .chain(quote.attribution.iter())
            .nth(segment_index)
            .and_then(|block| block.source.as_ref())
            .or(quote.source.as_ref());
    }
    block_source_range(block)
}

pub fn source_range_nodes_overlap(source: &SourceRange, visible: &SourceRange) -> bool {
    let image_child = |a: &str, b: &str| {
        a.strip_prefix(b)
            .is_some_and(|tail| tail.starts_with("-table-"))
    };
    source.start.spine == visible.start.spine
        && (image_child(&source.start.node, &visible.start.node)
            || image_child(&source.start.node, &visible.end.node)
            || source.start.node == visible.start.node
            || source.start.node == visible.end.node
            || source.end.node == visible.start.node
            || source.end.node == visible.end.node)
}

impl BookSource for TranslationBookSource {
    fn navigation_section(&self, index: usize) -> Result<Option<Section>, PublicationError> {
        match self.inner.navigation_section(index)? {
            Some(original) => Ok(Some(original)),
            None => self.inner.parse_section(index).map(Some),
        }
    }
    fn inner_source(&self) -> Option<&dyn BookSource> {
        Some(self.inner.as_ref())
    }
    fn book(&self) -> &Book {
        self.inner.book()
    }

    fn fixed_document(
        &self,
        index: usize,
    ) -> Result<Option<rebook_publication::FixedDocument>, PublicationError> {
        let mut document = self.inner.fixed_document(index)?;
        if let Some(rebook_publication::FixedDocument::Xhtml { paragraphs, .. }) = &mut document {
            let active = self
                .state
                .read()
                .is_ok_and(|s| active_translations(&s, index).is_some());
            if active {
                // Use the same validated and decoded translations as the semantic view.
                // Do not hold the state lock across source parsing.
                let section = self.parse_section(index)?;
                let by_source = section
                    .blocks
                    .iter()
                    .flat_map(Block::text_blocks)
                    .filter_map(|b| Some((b.source.as_ref()?.start.node.as_str(), b)))
                    .collect::<HashMap<_, _>>();
                for paragraph in paragraphs {
                    if let Some(block) = by_source.get(paragraph.source.start.node.as_str()) {
                        let text = crate::search::text_block_text(block);
                        if !text.trim().is_empty() && text != paragraph.text.as_ref() {
                            paragraph.translation = Some(text.into());
                        }
                    }
                }
            }
        }
        Ok(document)
    }

    fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
        let mut section = self.inner.parse_section(index)?;
        let is_pdf = self.fixed_page_replacement_only()
            || self
                .book()
                .sections
                .get(index)
                .is_some_and(|s| s.is_fixed_canvas());
        let state = self
            .state
            .read()
            .map_err(|_| PublicationError::InvalidPublication("正文翻译状态已损坏".to_owned()))?;
        let Some(translations) = active_translations(&state, index) else {
            return Ok(section);
        };
        let mode = normalized_translation_mode(is_pdf, state.mode);
        let mut rendered = Vec::with_capacity(section.blocks.len() * 2);
        for (block_index, block) in section.blocks.into_iter().enumerate() {
            let Some(translation) = translations.get(&block_index) else {
                rendered.push(block);
                continue;
            };
            let candidate = state.prepared_inputs.get(&(index, block_index));
            let raw_matches = candidate.is_some_and(|(raw, _)| raw == &block);
            let prepared_matches = raw_matches
                && candidate
                    .is_some_and(|(_, prepared)| prepared_input_matches(prepared, translation));
            if cfg!(debug_assertions)
                && translation
                    .whole
                    .iter()
                    .chain(translation.segments.values())
                    .any(|text| text.contains("<t-math-") || text.contains("<torto-math-"))
                && diagnostics::formula_mismatch(
                    candidate
                        .filter(|_| prepared_matches)
                        .map_or(&block, |(_, prepared)| prepared),
                    translation,
                )
            {
                diagnostics::event(
                    "translation.prepared_input_unavailable",
                    serde_json::json!({
                    "book":self.book().id,"title":self.book().metadata.title,"section":index,"block":block_index,
                    "selected_input":if prepared_matches { "prepared" } else { "raw" },
                    "raw_matches_snapshot":raw_matches,"prepared_structure_matches":prepared_matches,
                    "reason":if prepared_matches { "prepared_formula_mismatch" } else if candidate.is_none() { "missing_snapshot" } else if !raw_matches { "raw_changed" } else { "prepared_structure_mismatch" },
                        "current_raw":diagnostics::block(&block),
                        "remembered_raw":candidate.map(|(raw,_)| diagnostics::block(raw)),
                        "prepared":candidate.map(|(_,prepared)| diagnostics::block(prepared)),
                        "translation_whole":translation.whole.as_deref().map(diagnostics::translated),
                        "translation_segments":translation.segments.iter().take(12).map(|(segment,text)| serde_json::json!({"segment":segment,"text":diagnostics::translated(text)})).collect::<Vec<_>>()
                    }),
                );
            }
            let block = candidate
                .filter(|_| prepared_matches)
                .map_or(block, |(_, prepared)| prepared.clone());
            match block {
                Block::Text(mut original) => {
                    let Some(translation) = translation.whole.as_deref() else {
                        rendered.push(Block::Text(original));
                        continue;
                    };
                    let style = original
                        .content
                        .iter()
                        .find_map(|inline| match inline {
                            Inline::Text(run) => Some(run.style),
                            Inline::Ruby(run) => run.base.first().map(|r| r.style),
                            Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
                        })
                        .unwrap_or_default();
                    match mode {
                        TranslationMode::Replace => {
                            original.content =
                                replacement_block_content(translation, style, &original);
                            normalize_rtl_translation(&mut original);
                            rendered.push(Block::Text(original));
                        }
                        TranslationMode::Bilingual => {
                            let mut translated = original.clone();
                            let original_margin_after = original.style.margin_after;
                            original.style.margin_after = original_margin_after.min(6.0);
                            translated.content =
                                replacement_block_content(translation, style, &original);
                            normalize_rtl_translation(&mut translated);
                            translated.style.reference_owner = original
                                .source
                                .as_ref()
                                .map(rebook_publication::source_block_identity);
                            translated.source = None;
                            translated.style.margin_before = 0.0;
                            translated.style.margin_after = original_margin_after;
                            rendered.push(Block::Text(original));
                            rendered.push(Block::Text(translated));
                        }
                    }
                }
                Block::Quote(quote) if !translation.segments.is_empty() => {
                    rendered.push(Block::Quote(translated_quote(
                        quote,
                        &translation.segments,
                        mode,
                    )));
                }
                Block::Image(mut image) if image.text_layer.is_some() && is_pdf => {
                    apply_fixed_page_translation(&mut image, &translation.segments);
                    rendered.push(Block::Image(image));
                }
                Block::Image(image) if image.text_layer.is_some() => {
                    let Some(translation) = translation.whole.as_deref() else {
                        rendered.push(Block::Image(image));
                        continue;
                    };
                    let translated = translated_fixed_page_block(
                        translation,
                        (mode == TranslationMode::Replace)
                            .then(|| image.source.clone())
                            .flatten(),
                    );
                    if mode == TranslationMode::Replace {
                        rendered.push(Block::Text(translated));
                    } else {
                        rendered.push(Block::Image(image));
                        rendered.push(Block::Text(translated));
                    }
                }
                Block::Table(table) if !translation.segments.is_empty() => {
                    rendered.push(Block::Table(translated_table(
                        table,
                        &translation.segments,
                        mode,
                    )));
                }
                Block::Figure(figure) if !translation.segments.is_empty() => {
                    rendered.push(Block::Figure(translated_figure(
                        figure,
                        &translation.segments,
                        mode,
                    )));
                }
                Block::Note(mut note) if !translation.segments.is_empty() => {
                    apply_note_translation(&mut note, &translation.segments, mode);
                    rendered.push(Block::Note(note));
                }
                other => rendered.push(other),
            }
        }
        for block in &mut rendered {
            visit_note_text_blocks_mut(block, &mut 0, &mut |_, text| {
                for inline in &mut text.content {
                    if let Inline::Text(run) = inline
                        && run.style.display_writing_system.is_some()
                    {
                        run.style.display_writing_system = Some(state.target_writing_system);
                    }
                }
            });
        }
        section.blocks = rendered;
        Ok(section)
    }

    fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
        self.inner.resource(href)
    }
}

fn apply_note_translation(
    note: &mut NoteBlock,
    translations: &HashMap<usize, String>,
    mode: TranslationMode,
) {
    let mut segment_index = 0;
    for child in &mut note.blocks {
        visit_note_text_blocks_mut(child, &mut segment_index, &mut |index, text_block| {
            let Some(translation) = translations.get(&index) else {
                return;
            };
            let style = text_block
                .content
                .iter()
                .find_map(|inline| match inline {
                    Inline::Text(run) => Some(run.style),
                    Inline::Ruby(run) => run.base.first().map(|r| r.style),
                    Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
                })
                .unwrap_or_default();
            let translated = replacement_block_content(translation, style, text_block);
            if mode == TranslationMode::Replace {
                text_block.content = translated;
                normalize_rtl_translation(text_block);
            } else {
                text_block.content.push(Inline::Break);
                text_block.content.extend(translated);
            }
        });
    }
}

fn active_translations(
    state: &TranslationState,
    section_index: usize,
) -> Option<&HashMap<usize, StoredBlockTranslation>> {
    state
        .enabled
        .then(|| state.sections.get(&section_index))
        .flatten()
}

fn translated_table(
    mut table: rebook_publication::TableBlock,
    translations: &HashMap<usize, String>,
    mode: TranslationMode,
) -> rebook_publication::TableBlock {
    let rtl_cells: Vec<_> = table
        .rows
        .iter()
        .map(|row| {
            row.cells
                .iter()
                .map(|cell| cell.text.style.direction == rebook_publication::TextDirection::Rtl)
                .collect::<Vec<_>>()
        })
        .collect();
    for (cell_index, cell) in table.text_blocks_mut().enumerate() {
        let Some(translated) = translations.get(&cell_index) else {
            continue;
        };
        let style = cell
            .content
            .iter()
            .find_map(|inline| match inline {
                Inline::Text(run) => Some(run.style),
                Inline::Ruby(run) => run.base.first().map(|r| r.style),
                Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .unwrap_or_default();
        if mode == TranslationMode::Replace {
            let original = cell.content.clone();
            cell.content = replacement_content(translated, style, Some(&original));
            normalize_rtl_translation(cell);
        } else {
            let original = cell.content.clone();
            cell.content.push(Inline::Break);
            cell.content
                .extend(replacement_content(translated, style, Some(&original)));
        }
    }
    if mode == TranslationMode::Replace {
        for (row, rtl) in table.rows.iter_mut().zip(rtl_cells) {
            for (cell, was_rtl) in row.cells.iter_mut().zip(rtl) {
                if was_rtl && cell.text.style.direction == rebook_publication::TextDirection::Ltr {
                    cell.authored_alignment = Some(rebook_publication::TextAlignment::Start);
                }
            }
        }
    }
    table
}

fn translated_quote(
    mut quote: rebook_publication::QuoteBlock,
    translations: &HashMap<usize, String>,
    mode: TranslationMode,
) -> rebook_publication::QuoteBlock {
    let body_len = quote.body.len();
    quote.body = quote
        .body
        .into_iter()
        .enumerate()
        .flat_map(|(index, block)| translated_quote_text(block, translations.get(&index), mode))
        .collect();
    if let Some(attribution) = quote.attribution.take() {
        let mut translated = translated_quote_text(attribution, translations.get(&body_len), mode);
        quote.attribution = translated.pop();
        if !translated.is_empty() {
            quote.body.extend(translated);
        }
    }
    quote
}

fn translated_quote_text(
    mut original: TextBlock,
    translation: Option<&String>,
    mode: TranslationMode,
) -> Vec<TextBlock> {
    let Some(translation) = translation else {
        return vec![original];
    };
    let style = original
        .content
        .iter()
        .find_map(|inline| match inline {
            Inline::Text(run) => Some(run.style),
            Inline::Ruby(run) => run.base.first().map(|r| r.style),
            Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
        })
        .unwrap_or_default();
    if mode == TranslationMode::Replace {
        original.content = replacement_block_content(translation, style, &original);
        normalize_rtl_translation(&mut original);
        return vec![original];
    }
    let mut translated = original.clone();
    let original_margin_after = original.style.margin_after;
    original.style.margin_after = original_margin_after.min(6.0);
    translated.content = replacement_block_content(translation, style, &original);
    normalize_rtl_translation(&mut translated);
    translated.style.reference_owner = original
        .source
        .as_ref()
        .map(rebook_publication::source_block_identity);
    translated.source = None;
    translated.style.margin_before = 0.0;
    translated.style.margin_after = original_margin_after;
    vec![original, translated]
}

fn translated_figure(
    mut figure: FigureBlock,
    translations: &HashMap<usize, String>,
    mode: TranslationMode,
) -> FigureBlock {
    for (caption_index, caption) in figure.text_blocks_mut().enumerate() {
        let Some(translated) = translations.get(&caption_index) else {
            continue;
        };
        let style = caption
            .content
            .iter()
            .find_map(|inline| match inline {
                Inline::Text(run) => Some(run.style),
                Inline::Ruby(run) => run.base.first().map(|r| r.style),
                Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .unwrap_or_default();
        let original = caption.content.clone();
        if mode == TranslationMode::Replace {
            caption.content = replacement_content(translated, style, Some(&original));
            normalize_rtl_translation(caption);
        } else {
            caption.content.push(Inline::Break);
            caption
                .content
                .extend(replacement_content(translated, style, Some(&original)));
        }
    }
    figure
}

fn normalized_translation_mode(
    fixed_page_replacement_only: bool,
    mode: TranslationMode,
) -> TranslationMode {
    if fixed_page_replacement_only {
        TranslationMode::Replace
    } else {
        mode
    }
}

fn apply_fixed_page_translation(
    image: &mut rebook_publication::ImageBlock,
    translations: &HashMap<usize, String>,
) {
    let Some(layer) = image.text_layer.as_mut() else {
        return;
    };
    let mut source_offset = 0_u64;
    let segments = fixed_page_text_groups(layer)
        .into_iter()
        .filter_map(|segment| {
            let text = translations.get(&segment.index)?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            let replacement = FixedPageTextReplacementSegment {
                text: text.clone(),
                rect: segment.rect,
                source_offset,
            };
            source_offset = source_offset
                .saturating_add(u64::try_from(text.chars().count()).unwrap_or(u64::MAX))
                .saturating_add(1);
            Some(replacement)
        })
        .collect::<Vec<_>>();
    if segments.is_empty() {
        return;
    }
    layer.replacement = Some(FixedPageTextReplacement { segments });
}

struct FixedPageSourceSegment {
    index: usize,
    text: String,
    rect: FixedPageTextRect,
}

fn fixed_page_text_groups(layer: &FixedPageTextLayer) -> Vec<FixedPageSourceSegment> {
    let mut groups = Vec::<Vec<FixedPageSourceSegment>>::new();
    for segment in fixed_page_text_segments(layer) {
        let belongs_to_previous = groups
            .last()
            .is_some_and(|group| fixed_page_lines_share_paragraph(group, &segment));
        if !belongs_to_previous {
            groups.push(Vec::new());
        }
        groups.last_mut().unwrap().push(segment);
    }

    groups
        .into_iter()
        .enumerate()
        .filter_map(|(index, group)| {
            group.first()?;
            let text = join_fixed_page_lines(group.iter().map(|segment| segment.text.as_str()));
            if text.is_empty() {
                return None;
            }
            let (x0, y0, x1, y1) = group.iter().fold(
                (
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ),
                |bounds, segment| {
                    (
                        bounds.0.min(segment.rect.x),
                        bounds.1.min(segment.rect.y),
                        bounds.2.max(segment.rect.x + segment.rect.width),
                        bounds.3.max(segment.rect.y + segment.rect.height),
                    )
                },
            );
            Some(FixedPageSourceSegment {
                index,
                text,
                rect: FixedPageTextRect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                },
            })
        })
        .collect()
}

fn fixed_page_lines_share_paragraph(
    group: &[FixedPageSourceSegment],
    current: &FixedPageSourceSegment,
) -> bool {
    let Some(previous) = group.last() else {
        return false;
    };
    let line_height = previous.rect.height.max(current.rect.height).max(1.0);
    let vertical_step = current.rect.y - previous.rect.y;
    let vertical_gap = current.rect.y - (previous.rect.y + previous.rect.height);
    if vertical_step <= line_height * 0.25 || vertical_gap > line_height * 0.45 {
        return false;
    }
    let height_ratio = previous.rect.height.min(current.rect.height) / line_height;
    if height_ratio < 0.68 {
        return false;
    }
    let first = &group[0];
    if looks_like_section_heading(&first.text) {
        return false;
    }
    if current.rect.x > first.rect.x + line_height * 2.5 {
        return false;
    }
    if current.rect.x + line_height * 4.0 < first.rect.x
        && current.rect.width > first.rect.width * 1.25
    {
        return false;
    }
    if current.text.chars().count() < 20
        && current.rect.width < previous.rect.width * 0.35
        && previous.text.chars().count() > 40
    {
        return false;
    }
    if group.len() > 1
        && current.rect.width > first.rect.width * 1.35
        && previous.rect.width < current.rect.width * 0.8
    {
        return false;
    }
    let overlap = (previous.rect.x + previous.rect.width).min(current.rect.x + current.rect.width)
        - previous.rect.x.max(current.rect.x);
    let minimum_width = previous.rect.width.min(current.rect.width).max(1.0);
    overlap / minimum_width >= 0.35 || (current.rect.x - previous.rect.x).abs() <= line_height * 2.5
}

fn looks_like_section_heading(text: &str) -> bool {
    let Some(number) = text.split_whitespace().next() else {
        return false;
    };
    text.chars().count() < 80
        && number.contains('.')
        && number
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
}

fn fixed_page_group_is_translatable(text: &str) -> bool {
    text.chars()
        .filter(|character| character.is_alphabetic())
        .take(2)
        .count()
        >= 2
}

fn join_fixed_page_lines<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut joined = String::new();
    for line in lines {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            continue;
        }
        if joined.is_empty() {
            joined.push_str(&line);
            continue;
        }
        let joins_hyphenated_word =
            joined.ends_with('-') && line.chars().next().is_some_and(char::is_lowercase);
        if joins_hyphenated_word {
            joined.pop();
        } else {
            joined.push(' ');
        }
        joined.push_str(&line);
    }
    joined
}

fn fixed_page_text_segments(layer: &FixedPageTextLayer) -> Vec<FixedPageSourceSegment> {
    let mut groups = Vec::<Vec<&rebook_publication::FixedPageTextSpan>>::new();
    for span in layer
        .spans
        .iter()
        .filter(|span| valid_fixed_rect(span.rect))
    {
        let starts_new_group =
            groups
                .last()
                .and_then(|group| group.last())
                .is_some_and(|previous| {
                    let between =
                        char_slice(&layer.text, previous.char_range.end, span.char_range.start);
                    let horizontal_gap = span.rect.x - (previous.rect.x + previous.rect.width);
                    let height = span.rect.height.max(previous.rect.height).max(1.0);
                    let vertical_shift = (span.rect.y - previous.rect.y).abs();
                    between.contains('\n')
                        || horizontal_gap > height * 2.5
                        || horizontal_gap < -height * 2.5
                        || vertical_shift > height * 0.75
                });
        if starts_new_group || groups.is_empty() {
            groups.push(Vec::new());
        }
        groups.last_mut().unwrap().push(span);
    }

    groups
        .into_iter()
        .enumerate()
        .filter_map(|(index, group)| {
            let first = group.first()?;
            let last = group.last()?;
            let text = char_slice(&layer.text, first.char_range.start, last.char_range.end)
                .trim()
                .to_owned();
            if text.is_empty() {
                return None;
            }
            let (x0, y0, x1, y1) = group.iter().fold(
                (
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ),
                |bounds, span| {
                    (
                        bounds.0.min(span.rect.x),
                        bounds.1.min(span.rect.y),
                        bounds.2.max(span.rect.x + span.rect.width),
                        bounds.3.max(span.rect.y + span.rect.height),
                    )
                },
            );
            let padding = 1.5;
            let x = (x0 - padding).max(0.0);
            let y = (y0 - padding).max(0.0);
            let right = (x1 + padding).min(layer.width);
            let bottom = (y1 + padding).min(layer.height);
            (right > x && bottom > y).then_some(FixedPageSourceSegment {
                index,
                text,
                rect: FixedPageTextRect {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                },
            })
        })
        .collect()
}

fn valid_fixed_rect(rect: FixedPageTextRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

fn char_slice(text: &str, start: u64, end: u64) -> &str {
    let start = usize::try_from(start).unwrap_or(usize::MAX);
    let end = usize::try_from(end).unwrap_or(usize::MAX);
    let start = text
        .char_indices()
        .nth(start)
        .map_or(text.len(), |(index, _)| index);
    let end = text
        .char_indices()
        .nth(end)
        .map_or(text.len(), |(index, _)| index);
    text.get(start.min(end)..end).unwrap_or_default()
}

fn translated_fixed_page_block(text: &str, source: Option<SourceRange>) -> TextBlock {
    TextBlock {
        kind: TextBlockKind::Paragraph,
        content: replacement_content(text, TextStyle::default(), None),
        style: BlockStyle {
            margin_before: 16.0,
            margin_after: 16.0,
            ..BlockStyle::default()
        },
        source,
    }
}

fn translation_text(block: &TextBlock) -> String {
    let mut text = String::new();
    let mut math_index = 0;
    let mut image_index = 0;
    let mut citation = 0;
    let mut website = 0;
    let notes = rebook_layout::paragraph_footnotes(block);
    for (index, inline) in block.content.iter().enumerate() {
        if matches!(inline, Inline::Text(run) if run.style.inline_role == InlineRole::PageMarker) {
            continue;
        }
        let next = match inline {
            Inline::Text(run) => run.style.inline_citation,
            _ => 0,
        };
        if next != citation {
            if citation != 0 {
                text.push_str("</citation>");
            }
            if next != 0 {
                text.push_str(&format!("<citation id=\"{next}\">"));
            }
            citation = next;
        }
        if let Some(note) = notes.iter().find(|note| note.contains(&index)) {
            if index != note.start {
                continue;
            }
            let Inline::Text(first) = inline else {
                unreachable!()
            };
            if first.style.inline_role == InlineRole::Footnote {
                text.push_str(&format!("<inlinefootnote id=\"{}\">", note.start));
                for inline in &block.content[note.clone()] {
                    if let Inline::Text(run) = inline {
                        let mut run = run.clone();
                        run.style.inline_role = InlineRole::Normal;
                        push_translation_style_markup(&mut text, &run);
                    }
                }
                text.push_str("</inlinefootnote>");
            } else {
                text.push_str(&format!("<t-note-{}/>", note.start));
            }
            continue;
        }
        match inline {
            Inline::Text(run)
                if run
                    .link
                    .as_ref()
                    .and_then(PublicationUrl::website_url)
                    .is_some() =>
            {
                text.push_str(&format!("<t-web-{website}/>"));
                website += 1;
            }
            Inline::Ruby(run) => {
                for base in &run.base {
                    push_translation_style_markup(&mut text, base);
                }
            }
            Inline::Text(run) => push_translation_style_markup(&mut text, run),
            Inline::Math(_) => {
                push_math_placeholder(&mut text, math_index);
                math_index += 1;
            }
            Inline::Image(run) => {
                image_tags::push(&mut text, image_index, run);
                image_index += 1;
            }
            Inline::Break => text.push('\n'),
        }
    }
    if citation != 0 {
        text.push_str("</citation>");
    }
    text
}

fn translatable_text(block: &TextBlock) -> Option<String> {
    if block.style.floating_label.is_some() { return None; }
    if matches!(block.kind, TextBlockKind::HeadingOrdinal(_)) {
        let plain = block
            .content
            .iter()
            .flat_map(Inline::text_runs)
            .map(|run| run.text.as_str())
            .collect::<String>();
        let plain = plain.trim().to_ascii_lowercase();
        if rebook_publication::heading_ordinal_key(&plain).is_some()
            && plain
                .chars()
                .all(|ch| ch.is_ascii_digit() || ch == '.' || "ivxlcdm".contains(ch))
        {
            // Numeric/roman labels are language-independent. Keep their block
            // IDs and cached translations, but do not request a new translation.
            return None;
        }
    }
    block
        .content
        .iter()
        .flat_map(Inline::text_runs)
        // Print-page labels remain available for navigation, but translation_text
        // omits them. A marker-only block must not become an empty model input.
        .any(|run| run.style.inline_role != InlineRole::PageMarker
            && run.text.chars().any(|character| !character.is_whitespace()))
        .then_some(())
        .or_else(|| {
            block
                .content
                .iter()
                .any(|i| matches!(i,Inline::Image(r) if r.image.ocr_text.is_some()))
                .then_some(())
        })
        .map(|()| translation_text(block))
}

fn push_math_placeholder(output: &mut String, index: usize) {
    use std::fmt::Write as _;

    write!(
        output,
        "{MATH_PLACEHOLDER_PREFIX}{index}{MATH_PLACEHOLDER_SUFFIX}"
    )
    .expect("writing to a String should not fail");
}

fn math_placeholder_indices(text: &str) -> Result<Vec<usize>, ()> {
    let normalized = normalize_legacy_placeholder_tags(text);
    let text = normalized.as_ref();
    let mut rest = text;
    let mut indices = Vec::new();
    while let Some(start) = rest.find(MATH_PLACEHOLDER_PREFIX) {
        rest = &rest[start + MATH_PLACEHOLDER_PREFIX.len()..];
        let digit_count = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 || !rest[digit_count..].starts_with(MATH_PLACEHOLDER_SUFFIX) {
            return Err(());
        }
        indices.push(rest[..digit_count].parse().map_err(|_| ())?);
        rest = &rest[digit_count + MATH_PLACEHOLDER_SUFFIX.len()..];
    }
    Ok(indices)
}

pub(super) fn validate_translation_math_placeholders(
    source: &str,
    translation: &str,
) -> Result<(), String> {
    let expected =
        math_placeholder_indices(source).map_err(|()| "原文包含无效的公式占位符".to_owned())?;
    let actual = math_placeholder_indices(translation)
        .map_err(|()| "译文修改了公式占位符格式".to_owned())?;
    let mut expected = expected;
    let mut actual = actual;
    expected.sort_unstable();
    actual.sort_unstable();
    if actual == expected {
        Ok(())
    } else {
        Err("译文必须完整保留每个公式占位符且各出现一次".to_owned())
    }
}

fn image_placeholder_indices(text: &str) -> Result<Vec<usize>, ()> {
    let normalized = normalize_legacy_placeholder_tags(text);
    image_tags::tokens(&normalized).map(|tokens| tokens.iter().map(|t| t.id).collect())
}

pub(super) fn validate_translation_image_placeholders(
    source: &str,
    translated: &str,
) -> Result<(), String> {
    let source = normalize_legacy_placeholder_tags(source);
    let translated = normalize_legacy_placeholder_tags(translated);
    let mut expected = image_tags::tokens(&source)
        .map_err(|()| "Invalid source inline image placeholder".to_owned())?;
    let mut actual = image_tags::tokens(&translated)
        .map_err(|()| "Inline image placeholder format was changed".to_owned())?;
    expected.sort_by_key(|t| t.id);
    actual.sort_by_key(|t| t.id);
    if expected.len() == actual.len()
        && expected.windows(2).all(|pair| pair[0].id != pair[1].id)
        && expected
            .iter()
            .zip(&actual)
            .all(|(a, b)| image_tags::valid_pair(a, b))
    {
        Ok(())
    } else {
        Err("Preserve each inline image placeholder unchanged and exactly once".into())
    }
}

fn push_translation_style_markup(output: &mut String, run: &TextRun) {
    let mut closing = Vec::new();
    if let Some(scale) = translation_size_scale(run.style) {
        let scale = super::numbers::size_attribute(scale);
        output.push_str(&format!("<t-size scale=\"{scale}\">"));
        closing.push("</t-size>");
    }
    if run.style.inline_role == InlineRole::Footnote {
        output.push_str("<inlinefootnote>");
        closing.push("</inlinefootnote>");
    }
    match run.style.link_role {
        LinkRole::Normal => {}
        LinkRole::FootnoteReference => {
            output.push_str("<noteref>");
            closing.push("</noteref>");
        }
        LinkRole::FootnoteBacklink => {
            output.push_str("<noteback>");
            closing.push("</noteback>");
        }
    }
    if run.style.bold {
        if run.style.body_bold && !run.style.bold_emphasis {
            output.push_str("<b>"); closing.push("</b>");
        } else {
            output.push_str("<strong>"); closing.push("</strong>");
        }
    }
    if run.style.emphasis {
        output.push_str("<em>");
        closing.push("</em>");
    }
    if run.style.alternate_voice {
        output.push_str("<i>");
        closing.push("</i>");
    }
    if run.style.citation {
        output.push_str("<cite>");
        closing.push("</cite>");
    }
    if run.style.italic && !run.style.emphasis && !run.style.alternate_voice && !run.style.citation
    {
        output.push_str("<t-italic>");
        closing.push("</t-italic>");
    }
    if run.style.underline {
        output.push_str("<u>");
        closing.push("</u>");
    }
    match run.style.baseline {
        TextBaseline::Normal => {}
        TextBaseline::Superscript => {
            output.push_str("<sup>");
            closing.push("</sup>");
        }
        TextBaseline::Subscript => {
            output.push_str("<sub>");
            closing.push("</sub>");
        }
    }
    output.push_str(&run.text);
    for close in closing.into_iter().rev() {
        output.push_str(close);
    }
}

fn translation_size_scale(style: TextStyle) -> Option<f32> {
    if style.drop_cap.is_some() { return None; }
    let scale = if style.inline_size_scale.is_some() {
        Some(style.size_scale)
    } else {
        style.keyword_size_scale
    };
    scale.filter(|value| value.is_finite() && *value > 0.0)
}

/// A translated RTL paragraph uses LTR left alignment; other source styles stay intact.
fn normalize_rtl_translation(block: &mut TextBlock) {
    use rebook_publication::{TextAlignment, TextDirection};
    if block.style.authored_list_marker.is_some()
        || matches!(block.kind, TextBlockKind::ListItem { marker_visible: true, .. })
    {
        let text: String = block
            .content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                _ => None,
            })
            .collect();
        let leading_spaces = text.chars().take_while(|c| c.is_whitespace()).count();
        let value = text.trim_start();
        let image_marker = block
            .content
            .iter()
            .find(|inline| !matches!(inline, Inline::Text(run) if run.text.trim().is_empty()))
            .is_some_and(|inline| matches!(inline, Inline::Image(_)));
        let token_chars = if image_marker {
            Some(0)
        } else if value
            .chars()
            .next()
            .is_some_and(|c| "•●◦▪▫‣⁃·◇◆♦◊○■□※»①②③④⑤⑥⑦⑧⑨⑩⑪⑫⑬⑭⑮⑯⑰⑱⑲⑳".contains(c))
        {
            Some(1)
        } else if matches!(block.kind, TextBlockKind::ListItem { ordered: true, .. }) {
            value
                .char_indices()
                .take(7)
                .find(|(_, c)| matches!(c, '.' | ')' | '、' | '．' | '）' | ']'))
                .and_then(|(end, _)| {
                    let label = value[..end].trim_start_matches(['(', '（', '[']);
                    let valid = !label.is_empty()
                        && label.len() <= 3
                        && label.bytes().all(|c| c.is_ascii_digit())
                        || label.len() == 1 && label.bytes().all(|c| c.is_ascii_alphabetic())
                        || ["i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"]
                            .contains(&label.to_ascii_lowercase().as_str())
                        || ["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"]
                            .contains(&label);
                    // Native list numbering belongs to the source, not the
                    // model. A body abbreviation such as "i.e." is not a
                    // replacement for the generated item number.
                    let native_number = matches!(block.kind,
                        TextBlockKind::ListItem { ordinal, .. }
                            if label.parse::<u32>().ok() == Some(ordinal));
                    let native_alpha = block.style.list_marker_format.is_some()
                        && !label.is_empty() && label.len() <= 7
                        && label.bytes().all(|byte| byte.is_ascii_alphabetic())
                        && matches!(block.kind, TextBlockKind::ListItem { ordinal, .. }
                            if label.bytes().try_fold(0_u32, |number, byte| {
                                number.checked_mul(26)?.checked_add(u32::from(byte.to_ascii_lowercase() - b'a' + 1))
                            }) == Some(ordinal));
                    ((valid && block.style.authored_list_marker.is_some()) || native_number || native_alpha)
                        .then_some(value[..end].chars().count() + 1)
                })
        } else {
            None
        };
        if let Some(token_chars) = token_chars {
            let spaces = value
                .chars()
                .skip(token_chars)
                .take_while(|c| c.is_whitespace())
                .count();
            block.style.authored_list_marker = Some((leading_spaces + token_chars + spaces) as u32);
        } else {
            block.style.authored_list_marker = None;
            if let TextBlockKind::ListItem { marker_visible, .. } = &mut block.kind {
                *marker_visible = true;
            }
        }
    }
    if block.style.direction == TextDirection::Rtl {
        block.style.direction = TextDirection::Ltr;
        if block.style.paragraph_group.is_none()
            || !matches!(
                block.style.authored_alignment,
                Some(TextAlignment::Center | TextAlignment::End)
            )
        {
            block.style.align = TextAlignment::Start;
            block.style.authored_alignment = Some(TextAlignment::Start);
        }
        block.style.semantic_alignment = None;
        block.style.logical_alignment = false;
    }
}

fn replacement_block_content(text: &str, style: TextStyle, original: &TextBlock) -> Vec<Inline> {
    let math_count = original
        .content
        .iter()
        .filter(|inline| matches!(inline, Inline::Math(_)))
        .count();
    if cfg!(debug_assertions) && validate_math_placeholder_count(text, math_count).is_err() {
        diagnostics::event(
            "translation.formula_restore_fallback",
            serde_json::json!({
                "source":original.source,"kind":format!("{:?}",original.kind),
                "original":diagnostics::inlines(&original.content),"translation":diagnostics::translated(text),
                "expected_ids":(0..math_count).take(40).collect::<Vec<_>>(), "action":"keep_original"
            }),
        );
    }
    let mut content = replacement_content_with_whitespace(
        text,
        style,
        Some(&original.content),
        original.kind == TextBlockKind::Preformatted,
    );
    if matches!(original.kind, TextBlockKind::Heading(_)) {
        restore_heading_number_space(&original.content, &mut content);
    }
    content
}

fn restore_heading_number_space(original: &[Inline], translated: &mut [Inline]) {
    let plain = |content: &[Inline]| {
        content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                _ => None,
            })
            .collect::<String>()
    };
    let source = plain(original);
    let prefix_len = source
        .bytes()
        .take_while(|c| c.is_ascii_digit() || *c == b'.')
        .count();
    if prefix_len == 0
        || !source.as_bytes()[0].is_ascii_digit()
        || !source[prefix_len..].starts_with(char::is_whitespace)
    {
        return;
    }
    let prefix = &source[..prefix_len];
    let text = plain(translated);
    if !text.starts_with(prefix) || !text[prefix_len..].starts_with(char::is_alphabetic) {
        return;
    }
    let mut offset = prefix_len;
    for inline in translated {
        if let Inline::Text(run) = inline {
            if offset <= run.text.len() {
                run.text.insert(offset, ' ');
                break;
            }
            offset -= run.text.len();
        }
    }
}

fn replacement_content(text: &str, style: TextStyle, original: Option<&[Inline]>) -> Vec<Inline> {
    replacement_content_with_whitespace(text, style, original, false)
}

fn replacement_content_with_whitespace(
    text: &str,
    style: TextStyle,
    original: Option<&[Inline]>,
    preserve_whitespace: bool,
) -> Vec<Inline> {
    // Preformatted whitespace is content: prose normalization would erase
    // indentation, tabs, trailing spaces and alignment within code examples.
    let text = if preserve_whitespace {
        normalize_legacy_placeholder_tags(text)
    } else {
        std::borrow::Cow::Owned(normalize_translation_spacing(text))
    };
    let has_source = original.is_some();
    let original = original.unwrap_or_default();
    let math = original
        .iter()
        .filter_map(|inline| match inline {
            Inline::Math(run) => Some(run.clone()),
            Inline::Ruby(_) | Inline::Text(_) | Inline::Image(_) | Inline::Break => None,
        })
        .collect::<Vec<_>>();
    let images = original
        .iter()
        .filter(|inline| matches!(inline, Inline::Image(_)))
        .collect::<Vec<_>>();
    let image_ids = image_placeholder_indices(&text).map(|mut ids| {
        ids.sort_unstable();
        ids
    });
    let mut original_image_tags = String::new();
    for (index, image) in images.iter().enumerate() {
        if let Inline::Image(run) = image {
            image_tags::push(&mut original_image_tags, index, run);
        }
    }
    if validate_math_placeholder_count(&text, math.len()).is_err()
        || image_ids != Ok((0..images.len()).collect())
        || validate_translation_image_placeholders(&original_image_tags, &text).is_err()
    {
        // Never degrade structured formulas into untranslated LaTeX text. This
        // also safely handles translations cached by versions that exposed
        // formulas to the model as `$...$`.
        return if has_source {
            original.to_vec()
        } else {
            // Without a source, preserve the supplied text rather than interpreting
            // an unresolved placeholder as an index into an empty formula list.
            vec![Inline::Text(TextRun {
                text: text.into_owned(),
                style,
                link: None,
            })]
        };
    }
    let website_count = original.iter().filter(|inline| matches!(inline, Inline::Text(run) if run.link.as_ref().and_then(PublicationUrl::website_url).is_some())).count();
    if website_count > 0 && web_placeholder_ids(&text).ok() != Some((0..website_count).collect()) {
        return original.to_vec();
    }
    if has_source && (text.contains("<t-note-") || text.contains("<inlinefootnote id=")) {
        let source = translation_text(&TextBlock {
            content: original.to_vec(),
            kind: TextBlockKind::Paragraph,
            style: Default::default(),
            source: None,
        });
        if validate_translation_footnotes(&source, &text).is_err() {
            return original.to_vec();
        }
    }
    let style = neutral_translation_style(style, original);
    let mut styled = parse_inline_style_markup(&text, style)
        .unwrap_or_else(|| restore_original_baselines(&text, style, original));
    restore_source_sizes(&mut styled, original);
    if style.body_bold && !original.iter().flat_map(Inline::text_runs).any(|r| r.style.bold_emphasis) {
        // A model may alias <b> to <strong>; it cannot invent emphasis absent
        // from a uniformly styled source paragraph.
        for (_, run) in &mut styled { run.body_bold = true; run.bold_emphasis = false; }
    }
    let mut content = Vec::new();
    for (text, style) in styled {
        append_translated_span(&mut content, &text, style, original, &math, &images);
    }
    for inline in &mut content {
        if let Inline::Text(run) = inline {
            run.style.display_writing_system = Some(rebook_publication::WritingSystem::Unknown);
        }
    }
    if has_source {
        rebook_publication::media_references::restrict_translated_links(&mut content, original);
    }
    content
}

fn restore_source_sizes(styled: &mut [(String, TextStyle)], original: &[Inline]) {
    let mut scales = std::collections::HashMap::<u32, Option<(f32, Option<f32>)>>::new();
    for run in original.iter().flat_map(Inline::text_runs) {
        if let Some(scale) = translation_size_scale(run.style) {
            let key = super::numbers::size_attribute(scale)
                .parse::<f32>()
                .expect("formatted scale parses")
                .to_bits();
            scales
                .entry(key)
                .and_modify(|saved| {
                    if *saved != Some((scale, run.style.inline_size_scale)) {
                        *saved = None;
                    }
                })
                .or_insert(Some((scale, run.style.inline_size_scale)));
        }
    }
    for (_, style) in styled {
        if let Some(scale) = style.keyword_size_scale
            && let Some(Some((original, local))) = scales.get(&scale.to_bits())
        {
            style.keyword_size_scale = Some(*original);
            style.size_scale = *original;
            style.inline_size_scale = *local;
        }
    }
}

fn validate_math_placeholder_count(text: &str, math_count: usize) -> Result<(), ()> {
    let mut actual = math_placeholder_indices(text)?;
    actual.sort_unstable();
    (actual == (0..math_count).collect::<Vec<_>>())
        .then_some(())
        .ok_or(())
}

fn append_translated_span(
    content: &mut Vec<Inline>,
    text: &str,
    style: TextStyle,
    original: &[Inline],
    math: &[rebook_publication::MathRun],
    images: &[&Inline],
) {
    let mut rest = text;
    while let Some((start, prefix)) = [MATH_PLACEHOLDER_PREFIX, IMAGE_PLACEHOLDER_PREFIX]
        .into_iter()
        .filter_map(|prefix| rest.find(prefix).map(|start| (start, prefix)))
        .min_by_key(|(start, _)| *start)
    {
        append_translated_text(content, &rest[..start], style, original);
        if prefix == IMAGE_PLACEHOLDER_PREFIX {
            let Ok(token) = image_tags::at(rest, start) else {
                append_translated_text(content, rest, style, original);
                return;
            };
            if let Some(original) = images.get(token.id) {
                let mut restored = (**original).clone();
                if let Inline::Image(run) = &mut restored
                    && let (Some(ocr), Some(text)) = (&mut run.image.ocr_text, token.text)
                    && !ocr.literal
                {
                    ocr.translated = Some(image_tags::decode_text(text));
                }
                content.push(restored);
                rest = &rest[token.range.end..];
                continue;
            }
            append_translated_text(content, rest, style, original);
            return;
        }
        let token = &rest[start + prefix.len()..];
        let digit_count = token.bytes().take_while(u8::is_ascii_digit).count();
        let restored = token[..digit_count]
            .parse::<usize>()
            .ok()
            .and_then(|index| {
                if prefix == IMAGE_PLACEHOLDER_PREFIX {
                    images.get(index).map(|image| (**image).clone())
                } else {
                    math.get(index).cloned().map(Inline::Math)
                }
            });
        let Some(restored) =
            restored.filter(|_| token[digit_count..].starts_with(MATH_PLACEHOLDER_SUFFIX))
        else {
            append_translated_text(content, rest, style, original);
            return;
        };
        content.push(restored);
        rest = &token[digit_count + MATH_PLACEHOLDER_SUFFIX.len()..];
    }
    append_translated_text(content, rest, style, original);
}

fn append_translated_text(
    content: &mut Vec<Inline>,
    text: &str,
    style: TextStyle,
    original: &[Inline],
) {
    if let Some(start) = text.find("<t-note-") {
        let token = &text[start + "<t-note-".len()..];
        if let Some(end) = token.find("/>")
            && let Ok(index) = token[..end].parse::<usize>()
        {
            let block = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: original.to_vec(),
                style: Default::default(),
                source: None,
            };
            if let Some(note) = rebook_layout::paragraph_footnotes(&block)
                .into_iter()
                .find(|note| note.start == index)
            {
                append_translated_text(content, &text[..start], style, original);
                content.extend_from_slice(&original[note]);
                append_translated_text(content, &token[end + 2..], style, original);
                return;
            }
        }
    }
    if let Some(start) = text.find("<t-web-") {
        let token = &text[start + "<t-web-".len()..];
        if let Some(end) = token.find("/>")
            && let Ok(index) = token[..end].parse::<usize>()
            && let Some(Inline::Text(run)) = original.iter().filter(|inline|matches!(inline,Inline::Text(run) if run.link.as_ref().and_then(PublicationUrl::website_url).is_some())).nth(index)
        {
            append_translated_text(content,&text[..start],style,original);
            let mut run = run.clone(); run.style.inline_citation = style.inline_citation;
            content.push(Inline::Text(run));
            append_translated_text(content,&token[end+2..],style,original);
            return;
        }
    }
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            content.push(Inline::Break);
        }
        if !line.is_empty() {
            content.push(Inline::Text(TextRun {
                text: line.to_owned(),
                style,
                link: translated_footnote_link(line, style, original),
            }));
        }
    }
}

fn translated_footnote_link(
    translated_marker: &str,
    style: TextStyle,
    original: &[Inline],
) -> Option<PublicationUrl> {
    if style.link_role == LinkRole::Normal && style.baseline != TextBaseline::Superscript {
        return None;
    }
    let translated_marker = translated_marker.trim();
    let mut matches = original.iter().filter_map(|inline| {
        let Inline::Text(run) = inline else {
            return None;
        };
        ((run.style.link_role == style.link_role && run.style.link_role != LinkRole::Normal
            || style.link_role == LinkRole::Normal
                && run.style.baseline == TextBaseline::Superscript)
            && run.text.trim() == translated_marker)
            .then(|| run.link.clone())
            .flatten()
            .filter(|target| target.fragment().is_some())
    });
    let target = matches.next()?;
    matches.all(|other| other == target).then_some(target)
}

fn neutral_translation_style(fallback: TextStyle, original: &[Inline]) -> TextStyle {
    let mut style = original
        .iter()
        .find_map(|inline| match inline {
            Inline::Text(run) if run.style.baseline == TextBaseline::Normal && run.style.drop_cap.is_none() => Some(run.style),
            Inline::Ruby(_)
            | Inline::Text(_)
            | Inline::Math(_)
            | Inline::Image(_)
            | Inline::Break => None,
        })
        .unwrap_or(fallback);
    // Only a uniform paragraph-wide keyword can safely survive old unmarked
    // translations. Mixed spans are restored from explicit translation tags.
    if original
        .iter()
        .filter_map(|inline| match inline {
            Inline::Text(run) => Some(run.style.keyword_size_scale),
            _ => None,
        })
        .any(|size| size != style.keyword_size_scale)
    {
        style.keyword_size_scale = None;
    }
    // Unmarked output is the model's decision to use paragraph typography.
    // Explicit returned t-size tags are restored separately, including exact
    // authored ratios. Do not silently put an omitted inline variation back.
    if style.drop_cap.take().is_some() {
        style.keyword_size_scale = None;
    }
    style.inline_size_scale = None;
    style.size_scale = style.keyword_size_scale.unwrap_or(1.0);
    let body_bold = original.iter().flat_map(Inline::text_runs).any(|r| r.style.body_bold);
    style.bold = body_bold;
    style.bold_emphasis = false;
    style.body_bold = body_bold;
    style.italic = false;
    style.emphasis = false;
    style.alternate_voice = false;
    style.citation = false;
    style.inline_citation = 0;
    style.underline = false;
    style.baseline = TextBaseline::Normal;
    style.link_role = LinkRole::Normal;
    style.inline_role = InlineRole::Normal;
    style.language = TextLanguage::Unspecified;
    style.hyphenation = rebook_publication::HyphenationMode::Auto;
    style
}

fn normalize_translation_spacing(text: &str) -> String {
    let normalized = normalize_legacy_placeholder_tags(text);
    let text = normalized.as_ref();
    image_tags::normalize_spacing(text)
}

fn normalize_translation_line_spacing(line: &str) -> String {
    let mut collapsed = String::with_capacity(line.len());
    let mut pending_space = false;
    for character in line.chars() {
        if character.is_whitespace() {
            pending_space = !collapsed.is_empty();
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(character);
    }

    let collapsed = compact_baseline_markup_spacing(collapsed);
    let cjk_count = collapsed
        .chars()
        .filter(|character| is_cjk(*character))
        .count();
    let mut latin_word_count = 0;
    let mut in_latin_word = false;
    for character in collapsed.chars() {
        if character.is_ascii_alphanumeric() {
            if !in_latin_word {
                latin_word_count += 1;
            }
            in_latin_word = true;
        } else {
            in_latin_word = false;
        }
    }
    if cjk_count == 0 || cjk_count < latin_word_count {
        return collapsed;
    }

    let characters = collapsed.chars().collect::<Vec<_>>();
    let mut normalized = String::with_capacity(collapsed.len());
    for (index, character) in characters.iter().copied().enumerate() {
        if character != ' ' {
            normalized.push(character);
            continue;
        }
        let previous = characters.get(index.wrapping_sub(1)).copied();
        let next = characters.get(index + 1).copied();
        if previous.is_some_and(is_cjk) || next.is_some_and(is_cjk) {
            continue;
        }
        // The layout engine caps ordinary space stretch before sharing the
        // remaining justification across CJK boundaries. Keep real Latin
        // word spaces so UAX #14 and hit testing see the source text.
        normalized.push(' ');
    }
    normalized
}

fn compact_baseline_markup_spacing(mut text: String) -> String {
    for (spaced, compact) in [
        (" <sup>", "<sup>"),
        (" <sub>", "<sub>"),
        ("<sup> ", "<sup>"),
        ("<sub> ", "<sub>"),
        (" </sup>", "</sup>"),
        (" </sub>", "</sub>"),
    ] {
        text = text.replace(spaced, compact);
    }
    text
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x2E80..=0x2FFF
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranslationStyleTag {
    KeywordSize,
    Bold,
    BodyBold,
    Emphasis,
    AlternateVoice,
    Citation,
    PresentationItalic,
    Underline,
    Superscript,
    Subscript,
    FootnoteReference,
    FootnoteBacklink,
    InlineFootnote,
    InlineCitation,
}

fn parse_inline_style_markup(
    text: &str,
    default_style: TextStyle,
) -> Option<Vec<(String, TextStyle)>> {
    let mut rest = text;
    let mut styled = Vec::new();
    let mut stack = Vec::new();
    let mut style = default_style;
    let mut found = false;
    while let Some((start, tag, opening, token)) = next_translation_style_tag(rest) {
        if start > 0 {
            styled.push((rest[..start].to_owned(), style));
        }
        rest = &rest[start + token.len()..];
        if opening {
            stack.push((tag, style));
            style = apply_translation_style_tag(style, tag);
            if tag == TranslationStyleTag::InlineCitation {
                let id = token
                    .strip_prefix("<citation id=\"")?
                    .strip_suffix("\">")?
                    .parse::<u32>()
                    .ok()?;
                if id == 0 || style.inline_citation != 0 {
                    return None;
                }
                style.inline_citation = id;
            }
            if tag == TranslationStyleTag::KeywordSize {
                let scale = token
                    .strip_prefix("<t-size scale=\"")?
                    .strip_suffix("\">")?
                    .parse::<f32>()
                    .ok()?;
                if !scale.is_finite() || scale <= 0.0 {
                    return None;
                }
                style.keyword_size_scale = Some(scale);
                style.size_scale = scale;
            }
        } else {
            let (open_tag, previous) = stack.pop()?;
            if open_tag != tag {
                return None;
            }
            style = previous;
        }
        found = true;
    }
    if !rest.is_empty() {
        styled.push((rest.to_owned(), style));
    }
    (found && stack.is_empty()).then_some(styled)
}

fn next_translation_style_tag(text: &str) -> Option<(usize, TranslationStyleTag, bool, &str)> {
    let fixed = [
        ("</citation>", TranslationStyleTag::InlineCitation, false),
        ("</t-size>", TranslationStyleTag::KeywordSize, false),
        ("<strong>", TranslationStyleTag::Bold, true),
        ("</strong>", TranslationStyleTag::Bold, false),
        ("<b>", TranslationStyleTag::BodyBold, true),
        ("</b>", TranslationStyleTag::BodyBold, false),
        ("<em>", TranslationStyleTag::Emphasis, true),
        ("</em>", TranslationStyleTag::Emphasis, false),
        ("<i>", TranslationStyleTag::AlternateVoice, true),
        ("</i>", TranslationStyleTag::AlternateVoice, false),
        ("<cite>", TranslationStyleTag::Citation, true),
        ("</cite>", TranslationStyleTag::Citation, false),
        ("<t-italic>", TranslationStyleTag::PresentationItalic, true),
        (
            "</t-italic>",
            TranslationStyleTag::PresentationItalic,
            false,
        ),
        ("<u>", TranslationStyleTag::Underline, true),
        ("</u>", TranslationStyleTag::Underline, false),
        ("<sup>", TranslationStyleTag::Superscript, true),
        ("</sup>", TranslationStyleTag::Superscript, false),
        ("<sub>", TranslationStyleTag::Subscript, true),
        ("</sub>", TranslationStyleTag::Subscript, false),
        ("<noteref>", TranslationStyleTag::FootnoteReference, true),
        ("</noteref>", TranslationStyleTag::FootnoteReference, false),
        ("<noteback>", TranslationStyleTag::FootnoteBacklink, true),
        ("</noteback>", TranslationStyleTag::FootnoteBacklink, false),
        (
            "<inlinefootnote>",
            TranslationStyleTag::InlineFootnote,
            true,
        ),
        (
            "</inlinefootnote>",
            TranslationStyleTag::InlineFootnote,
            false,
        ),
    ]
    .into_iter()
    .filter_map(|(token, tag, opening)| text.find(token).map(|index| (index, tag, opening, token)))
    .min_by_key(|(index, _, opening, _)| (*index, !*opening));
    let sized = text.find("<t-size scale=\"").and_then(|start| {
        let end = text[start..].find('>')? + start + 1;
        Some((
            start,
            TranslationStyleTag::KeywordSize,
            true,
            &text[start..end],
        ))
    });
    let citation = text.find("<citation id=\"").and_then(|start| {
        let end = text[start..].find('>')? + start + 1;
        Some((
            start,
            TranslationStyleTag::InlineCitation,
            true,
            &text[start..end],
        ))
    });
    let note = text.find("<inlinefootnote id=\"").and_then(|start| {
        let end = text[start..].find('>')? + start + 1;
        Some((
            start,
            TranslationStyleTag::InlineFootnote,
            true,
            &text[start..end],
        ))
    });
    fixed
        .into_iter()
        .chain(note)
        .chain(citation)
        .chain(sized)
        .min_by_key(|(index, _, opening, _)| (*index, !*opening))
}

fn apply_translation_style_tag(mut style: TextStyle, tag: TranslationStyleTag) -> TextStyle {
    match tag {
        TranslationStyleTag::KeywordSize | TranslationStyleTag::InlineCitation => {}
        TranslationStyleTag::Bold => { style.bold = true; style.bold_emphasis = true; }
        TranslationStyleTag::BodyBold => style.bold = true,
        TranslationStyleTag::Emphasis => {
            style.italic = true;
            style.emphasis = true;
        }
        TranslationStyleTag::AlternateVoice => {
            style.italic = true;
            style.alternate_voice = true;
        }
        TranslationStyleTag::Citation => {
            style.italic = true;
            style.citation = true;
        }
        TranslationStyleTag::PresentationItalic => style.italic = true,
        TranslationStyleTag::Underline => style.underline = true,
        TranslationStyleTag::Superscript => {
            style = baseline_style(style, TextBaseline::Superscript);
        }
        TranslationStyleTag::Subscript => {
            style = baseline_style(style, TextBaseline::Subscript);
        }
        TranslationStyleTag::FootnoteReference => {
            style.link_role = LinkRole::FootnoteReference;
        }
        TranslationStyleTag::FootnoteBacklink => {
            style.link_role = LinkRole::FootnoteBacklink;
        }
        TranslationStyleTag::InlineFootnote => {
            style.inline_role = InlineRole::Footnote;
        }
    }
    style
}

fn baseline_style(mut style: TextStyle, baseline: TextBaseline) -> TextStyle {
    style.baseline = baseline;
    style.size_scale *= 0.75;
    style
}

fn restore_original_baselines(
    text: &str,
    default_style: TextStyle,
    original: &[Inline],
) -> Vec<(String, TextStyle)> {
    // Explicit source identities take precedence over legacy textual matching.
    // Otherwise a note numbered "1" can style a placeholder ID (or a year in
    // the prose), splitting the token before append_translated_text sees it.
    let block = TextBlock {
        kind: TextBlockKind::Paragraph,
        content: original.to_vec(),
        style: Default::default(),
        source: None,
    };
    let explicit_notes: Vec<_> = rebook_layout::paragraph_footnotes(&block)
        .into_iter()
        .filter(|range| text.contains(&format!("<t-note-{}/>", range.start)))
        .collect();
    let original_length = original
        .iter()
        .map(|inline| match inline {
            Inline::Text(run) => run.text.chars().count(),
            Inline::Ruby(run) => run.source_char_len(),
            Inline::Break => 1,
            Inline::Math(_) | Inline::Image(_) => 0,
        })
        .sum::<usize>()
        .max(1);
    let mut original_offset = 0;
    let markers = original
        .iter()
        .enumerate()
        .filter_map(|(index, inline)| match inline {
            Inline::Ruby(run) => {
                original_offset += run.source_char_len();
                None
            }
            Inline::Text(run) => {
                let offset = original_offset;
                original_offset += run.text.chars().count();
                if explicit_notes.iter().any(|range| range.contains(&index)) {
                    return None;
                }
                (run.style.baseline != TextBaseline::Normal
                    || run.style.link_role != LinkRole::Normal
                    || run.style.inline_role == InlineRole::Footnote)
                    .then_some((
                        run.text.as_str(),
                        run.style,
                        offset.saturating_mul(1_000) / original_length,
                    ))
                    .filter(|_| !run.text.is_empty())
            }
            Inline::Break => {
                original_offset += 1;
                None
            }
            Inline::Math(_) | Inline::Image(_) => None,
        })
        .collect::<Vec<_>>();
    if markers.is_empty() {
        return vec![(text.to_owned(), default_style)];
    }

    let target_length = text.chars().count().max(1);
    let mut cursor = 0;
    let mut styled = Vec::new();
    for (marker, marker_style, relative_offset) in markers {
        let Some(start) = best_marker_match(text, marker, cursor, relative_offset, target_length)
        else {
            continue;
        };
        if start > cursor {
            let prefix = text[cursor..start].trim_end_matches(|character: char| {
                character.is_whitespace() || character == '\u{200b}'
            });
            if !prefix.is_empty() {
                styled.push((prefix.to_owned(), default_style));
            }
        }
        let end = start + marker.len();
        styled.push((text[start..end].to_owned(), marker_style));
        cursor = end;
    }
    if cursor < text.len() {
        styled.push((text[cursor..].to_owned(), default_style));
    }
    if styled.is_empty() {
        vec![(text.to_owned(), default_style)]
    } else {
        styled
    }
}

fn best_marker_match(
    text: &str,
    marker: &str,
    cursor: usize,
    relative_offset: usize,
    target_length: usize,
) -> Option<usize> {
    let protected: Vec<_> = text
        .match_indices("<t-")
        .filter_map(|(start, _)| text[start..].find("/>").map(|end| start..start + end + 2))
        .collect();
    text[cursor..]
        .match_indices(marker)
        .map(|(offset, _)| cursor + offset)
        .filter(|start| {
            !protected
                .iter()
                .any(|range| *start < range.end && *start + marker.len() > range.start)
        })
        .min_by(|left, right| {
            let score = |byte_index: usize| {
                let char_index = text[..byte_index].chars().count();
                char_index
                    .saturating_mul(1_000)
                    .abs_diff(relative_offset.saturating_mul(target_length))
            };
            score(*left).cmp(&score(*right))
        })
}

#[cfg(test)]
mod tests {

    #[test]
    fn translations_keep_default_bold_separate_from_local_emphasis_in_both_layouts() {
        let run = |text:&str, local:bool| Inline::Text(TextRun{text:text.into(),link:None,
            style:TextStyle{bold:true,body_bold:!local,bold_emphasis:local,..Default::default()}});
        let original=vec![run("Default face ",false),run("important",true),run(" rest",false)];
        let block=TextBlock{kind:TextBlockKind::Paragraph,content:original.clone(),style:Default::default(),source:None};
        assert_eq!(translation_text(&block),"<b>Default face </b><strong>important</strong><b> rest</b>");
        let translated=replacement_content("<b>正文</b><strong>重点</strong><b>其余</b>",TextStyle::default(),Some(&original));
        let runs:Vec<_>=translated.iter().flat_map(Inline::text_runs).collect();
        assert!(runs.iter().all(|r|r.style.bold),"Classic translation keeps the authored default face");
        assert!(runs.iter().filter(|r|r.text=="重点").all(|r|r.style.bold_emphasis));
        assert!(runs.iter().filter(|r|r.text!="重点").all(|r|r.style.body_bold&&!r.style.bold_emphasis));
        let plain=vec![run("Default face",false)];
        let aliased=replacement_content("<strong>正文</strong>",TextStyle::default(),Some(&plain));
        assert!(aliased.iter().flat_map(Inline::text_runs).all(|r|r.style.body_bold&&!r.style.bold_emphasis));
    }

    #[test]
    fn translated_prose_cannot_invent_media_links_but_keeps_source_references() {
        let original = vec![Inline::Text(TextRun {
            text: "Each kana represents a sound. See Figure 11.1.".into(),
            style: TextStyle::default(),
            link: None,
        })];
        let translated = replacement_content(
            "每个假名代表一个声音，见图 11.1。另见表一。",
            TextStyle::default(),
            Some(&original),
        );
        let refs = rebook_publication::media_references::inline_references(&translated);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].key.number, "11.1");
        assert_eq!(
            refs[0].key.kind,
            rebook_publication::media_references::MediaKind::Figure
        );
    }

    #[test]
    fn translated_container_members_keep_alignment_and_group_identity() {
        use rebook_publication::{TextAlignment, TextDirection};
        for align in [TextAlignment::Center, TextAlignment::End] {
            let original = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![],
                source: None,
                style: BlockStyle {
                    direction: TextDirection::Rtl,
                    align,
                    authored_alignment: Some(align),
                    paragraph_group: Some(17),
                    ..Default::default()
                },
            };
            for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
                let translated =
                    translated_quote_text(original.clone(), Some(&"译文".to_owned()), mode);
                let block = translated.last().unwrap();
                assert_eq!(block.style.paragraph_group, Some(17));
                assert_eq!(block.style.align, align);
                assert_eq!(block.style.authored_alignment, Some(align));
            }
        }
    }

    #[test]
    fn only_rtl_translation_changes_alignment_and_bilingual_keeps_original() {
        use rebook_publication::{TextAlignment, TextDirection};
        for direction in [TextDirection::Rtl, TextDirection::Ltr, TextDirection::Auto] {
            let original = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "source".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle {
                    direction,
                    align: TextAlignment::Center,
                    authored_alignment: Some(TextAlignment::Center),
                    ..Default::default()
                },
                source: None,
            };
            let translation = "??".to_owned();
            for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
                let blocks = translated_quote_text(original.clone(), Some(&translation), mode);
                if mode == TranslationMode::Bilingual {
                    assert_eq!(blocks[0].style.direction, original.style.direction);
                    assert_eq!(blocks[0].style.align, original.style.align);
                    assert_eq!(
                        blocks[0].style.authored_alignment,
                        original.style.authored_alignment
                    );
                }
                let translated = blocks.last().unwrap();
                if direction == TextDirection::Rtl {
                    assert_eq!(translated.style.direction, TextDirection::Ltr);
                    assert_eq!(translated.style.align, TextAlignment::Start);
                    assert_eq!(
                        translated.style.authored_alignment,
                        Some(TextAlignment::Start)
                    );
                    assert!(!translated.style.logical_alignment);
                } else {
                    assert_eq!(translated.style, original.style);
                }
            }
        }
    }

    #[test]
    fn translated_authored_list_prefix_uses_its_current_whitespace() {
        for (text, expected) in [
            ("●正文", Some(1)),
            ("● 正文", Some(2)),
            ("12.  正文", Some(5)),
            ("正文", None),
            ("Hello. World", None),
        ] {
            let mut block = TextBlock {
                kind: TextBlockKind::ListItem {
                    ordered: text.starts_with('1'),
                    ordinal: 1,
                    depth: 0,
                    marker_visible: false,
                },
                content: vec![Inline::Text(TextRun {
                    text: text.into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle {
                    authored_list_marker: Some(2),
                    list_group: Some(10),
                    ..Default::default()
                },
                source: None,
            };
            normalize_rtl_translation(&mut block);
            assert_eq!(block.style.authored_list_marker, expected);
            assert_eq!(block.style.list_group, Some(10));
            if expected.is_none() {
                assert!(matches!(
                    block.kind,
                    TextBlockKind::ListItem {
                        marker_visible: true,
                        ..
                    }
                ));
            }
        }
    }

    #[test]
    fn translated_native_lists_deduplicate_model_markers_without_stripping_body_symbols() {
        for (text, ordered, expected) in [
            ("• 译文", false, Some(2)),
            ("●译文", false, Some(1)),
            ("12. 译文", true, Some(4)),
            ("译文", false, None),
            ("-5 is a negative number", false, None),
            ("|A| is a magnitude", false, None),
            ("i.e. an explanation", true, None),
            ("2024. Historical context", true, None),
            ("L. 译文", true, Some(3)),
        ] {
            let mut block = TextBlock {
                kind: TextBlockKind::ListItem { ordered, ordinal: 12, depth: 0, marker_visible: true },
                content: vec![Inline::Text(TextRun { text: text.into(), style: Default::default(), link: None })],
                style: BlockStyle { list_group: Some(10),
                    list_marker_format: text.starts_with("L. ").then_some(rebook_publication::ListMarkerFormat::UpperAlpha),
                    ..Default::default() },
                source: None,
            };
            normalize_rtl_translation(&mut block);
            assert_eq!(block.style.authored_list_marker, expected, "{text}");
            assert_eq!(block.style.list_group, Some(10));
            assert_eq!(block.content[0].text_runs()[0].text, text);
        }
        let mut paragraph = TextBlock { kind: TextBlockKind::Paragraph,
            content: vec![Inline::Text(TextRun { text: "• actual prose".into(), style: Default::default(), link: None })],
            style: Default::default(), source: None };
        normalize_rtl_translation(&mut paragraph);
        assert_eq!(paragraph.style.authored_list_marker, None);
    }

    #[test]
    fn ruby_only_prose_is_translatable_without_pronunciation_text() {
        use rebook_publication::{RubyRun, TextBlockKind};
        let base = TextRun {
            text: "山路".into(),
            style: Default::default(),
            link: None,
        };
        let annotation = TextRun {
            text: "やまみち".into(),
            style: Default::default(),
            link: None,
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Ruby(Box::new(RubyRun {
                base: vec![base],
                annotation: vec![annotation],
                below: false,
            }))],
            style: Default::default(),
            source: None,
        };
        assert_eq!(translatable_text(&block).as_deref(), Some("山路"));
        assert_eq!(crate::plugins::search::text_block_text(&block), "山路");
    }
    use rebook_publication::{
        BlockStyle, FigureBlock, FixedPageTextLayer, FixedPageTextRect, FixedPageTextSpan,
        ImageBlock, ImageStyle, Metadata, NoteBlockKind, PublicationId, QuoteBlock,
        RenditionLayout, SourceAnchor, SourceRange, SpineItem, SpineItemId, TextBlock,
        TextBlockKind,
    };

    use super::*;

    #[test]
    fn translated_heading_restores_number_separator_across_styled_runs() {
        let inline = |text: &str| {
            Inline::Text(TextRun {
                text: text.into(),
                style: TextStyle::default(),
                link: None,
            })
        };
        let mut original = TextBlock {
            kind: TextBlockKind::Heading(2),
            content: vec![inline("1.5.2"), inline(" Alternative Text Entry")],
            style: BlockStyle::default(),
            source: None,
        };
        for translated in [
            "1.5.2掌上电脑的替代文本输入方法",
            "1.5.2 掌上电脑的替代文本输入方法",
            "<strong>1.5.2</strong><em>掌上电脑的替代文本输入方法</em>",
        ] {
            let result = replacement_block_content(translated, TextStyle::default(), &original);
            let text: String = result
                .iter()
                .filter_map(|item| match item {
                    Inline::Text(run) => Some(run.text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(text, "1.5.2 掌上电脑的替代文本输入方法");
        }
        original.kind = TextBlockKind::Paragraph;
        let result = replacement_block_content("1.5.2掌上电脑", TextStyle::default(), &original);
        assert!(matches!(&result[0], Inline::Text(run) if run.text == "1.5.2掌上电脑"));
        original.kind = TextBlockKind::Heading(2);
        original.content = vec![inline("2020年")];
        let result = replacement_block_content("2020年", TextStyle::default(), &original);
        assert!(matches!(&result[0], Inline::Text(run) if run.text == "2020年"));
    }

    struct TestSource {
        book: Book,
        section: Section,
    }

    impl BookSource for TestSource {
        fn book(&self) -> &Book {
            &self.book
        }

        fn parse_section(&self, _index: usize) -> Result<Section, PublicationError> {
            Ok(self.section.clone())
        }

        fn resource(&self, _href: &PublicationUrl) -> Result<Resource, PublicationError> {
            unreachable!()
        }
    }

    fn source() -> Arc<dyn BookSource> {
        let spine = SpineItemId::new("chapter").unwrap();
        let href = PublicationUrl::parse("chapter.xhtml").unwrap();
        Arc::new(TestSource {
            book: Book {
                id: PublicationId::new("translation-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![SpineItem {
                    id: spine.clone(),
                    href: href.clone(),
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: Vec::new(),
            },
            section: Section {
                id: spine.clone(),
                href,
                blocks: vec![Block::Text(TextBlock {
                    kind: TextBlockKind::Paragraph,
                    content: vec![Inline::Text(TextRun {
                        text: "Hello".into(),
                        style: TextStyle::default(),
                        link: None,
                    })],
                    style: BlockStyle::default(),
                    source: Some(SourceRange {
                        start: SourceAnchor {
                            spine: spine.clone(),
                            node: "p-1".into(),
                            text_offset: 0,
                        },
                        end: SourceAnchor {
                            spine,
                            node: "p-1".into(),
                            text_offset: 5,
                        },
                    }),
                })],
                anchors: Vec::new(),
            },
        })
    }

    fn fixed_page_source() -> Arc<dyn BookSource> {
        let spine = SpineItemId::new("pdf-page").unwrap();
        let href = PublicationUrl::parse("page.xhtml").unwrap();
        let image_href = PublicationUrl::parse("page.png").unwrap();
        Arc::new(TestSource {
            book: Book {
                id: PublicationId::new("translation-pdf-test").unwrap(),
                metadata: Metadata {
                    layout: RenditionLayout::PrePaginated,
                    ..Metadata::default()
                },
                cover: None,
                sections: vec![SpineItem {
                    id: spine.clone(),
                    href: href.clone(),
                    // PdfPublication reuses DirectBookSource, whose fixed-page
                    // descriptors are XHTML even though the opened format is PDF.
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: Vec::new(),
            },
            section: Section {
                id: spine.clone(),
                href,
                blocks: vec![Block::Image(ImageBlock {
                    decoration: None,
                    ocr_text: None,
                    formula_image: false,
                    formula: None,
                    href: image_href,
                    alt: "PDF page".into(),
                    style: ImageStyle::default(),
                    source: Some(SourceRange {
                        start: SourceAnchor {
                            spine: spine.clone(),
                            node: "pdf-page-text".into(),
                            text_offset: 0,
                        },
                        end: SourceAnchor {
                            spine,
                            node: "pdf-page-text".into(),
                            text_offset: 9,
                        },
                    }),
                    text_layer: Some(FixedPageTextLayer {
                        width: 100.0,
                        height: 100.0,
                        text: "Hello PDF".into(),
                        spans: vec![FixedPageTextSpan {
                            char_range: 0..9,
                            rect: FixedPageTextRect {
                                x: 10.0,
                                y: 10.0,
                                width: 60.0,
                                height: 12.0,
                            },
                        }],
                        replacement: None,
                    }),
                })],
                anchors: Vec::new(),
            },
        })
    }

    fn block_text(block: &Block) -> String {
        let Block::Text(block) = block else {
            panic!("expected text block");
        };
        text_block_text(block)
    }

    #[test]
    fn preformatted_translation_preserves_whitespace_in_replace_and_bilingual_views() {
        let original = "<html>\n    ...\n     <dl epub:type=\"glossary\">\n         <dt><dfn>Brimstone</dfn></dt>\n         <dd>Sulphur; See Sulphur.</dd>\n     </dl>\n    ...\n</html>";
        let translated = "<html>\n    ...\n     <dl epub:type=\"glossary\">\n         <dt><dfn>硫磺</dfn></dt>\n         <dd>硫；参见硫。</dd>\n     </dl>\n    ...\n</html>";
        let base = source();
        let escaped = original
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let section = rebook_html::parse_section(
            &format!("<html><body><pre>{escaped}</pre><p>Original prose</p></body></html>"),
            &base.book().sections[0],
            |_| None,
        )
        .unwrap();
        assert_eq!(block_text(&section.blocks[0]), original);
        for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
            let overlay = TranslationBookSource::new(
                Arc::new(TestSource {
                    book: base.book().clone(),
                    section: section.clone(),
                }),
                mode,
            );
            overlay.set_enabled(true).unwrap();
            overlay.set_target_language("简体中文").unwrap();
            overlay
                .store_batch(
                    0,
                    &[
                        BlockTranslation {
                            block_index: 0,
                            segment_index: None,
                            text: translated.into(),
                        },
                        BlockTranslation {
                            block_index: 1,
                            segment_index: None,
                            text: "  普通    正文  ".into(),
                        },
                    ],
                )
                .unwrap();
            let displayed = overlay.parse_section(0).unwrap();
            let translated_index = usize::from(mode == TranslationMode::Bilingual);
            let Block::Text(code) = &displayed.blocks[translated_index] else {
                panic!("code block")
            };
            assert_eq!(code.kind, TextBlockKind::Preformatted);
            assert_eq!(text_block_text(code), translated);
            assert_eq!(block_text(displayed.blocks.last().unwrap()), "普通正文");
            if mode == TranslationMode::Bilingual {
                assert_eq!(block_text(&displayed.blocks[0]), original);
            }
            overlay.set_enabled(false).unwrap();
            assert_eq!(
                block_text(&overlay.parse_section(0).unwrap().blocks[0]),
                original
            );
        }
    }

    #[test]
    fn preformatted_translation_keeps_tabs_blank_lines_and_alignment_spaces() {
        let text = "\n\tif ready:\n\t\tlabel = \"甲  乙\"  # 注释\n\n    column_a    column_b  \n";
        let original = TextBlock {
            kind: TextBlockKind::Preformatted,
            content: vec![],
            style: BlockStyle::default(),
            source: None,
        };
        let content = replacement_block_content(text, TextStyle::default(), &original);
        assert_eq!(
            text_block_text(&TextBlock {
                content,
                ..original
            }),
            text
        );
    }

    #[test]
    fn translation_spacing_collapses_llm_whitespace_and_protects_latin_phrases() {
        assert_eq!(
            normalize_translation_spacing("OER    运动由 Dick      Durbin 提出"),
            "OER运动由Dick Durbin提出"
        );
        assert_eq!(
            normalize_translation_spacing("A long English sentence keeps normal spaces"),
            "A long English sentence keeps normal spaces"
        );
        assert_eq!(
            normalize_translation_spacing("主要优势。   <sup> 19 </sup>"),
            "主要优势。<sup>19</sup>"
        );
        assert_eq!(
            normalize_translation_spacing("word <sup>19</sup> next"),
            "word<sup>19</sup> next"
        );
        assert_eq!(
            normalize_translation_spacing("H <sub> 2 </sub> O"),
            "H<sub>2</sub> O"
        );
    }

    #[test]
    fn replacement_preserves_inline_heading_images_at_their_relative_position() {
        let image = rebook_publication::InlineImageRun {
            image: ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: false,
                formula: None,
                href: PublicationUrl::parse("images/chapter-icon.jpg").unwrap(),
                alt: String::new(),
                style: ImageStyle::default(),
                source: None,
                text_layer: None,
            },
            size_scale: 1.0,
            intrinsic_sizing: false,
            vertical_align: rebook_publication::InlineImageAlignment::Baseline,
            presentation: true,
        };
        let original = vec![
            Inline::Image(Box::new(image.clone())),
            Inline::Text(TextRun {
                text: "Why Goal Setting Is Broken".into(),
                style: TextStyle::default(),
                link: None,
            }),
        ];

        assert_eq!(
            translation_text(&TextBlock {
                kind: TextBlockKind::Heading(1),
                content: original.clone(),
                style: BlockStyle::default(),
                source: None,
            }),
            "<t-img-0/>Why Goal Setting Is Broken"
        );
        let translated = replacement_content(
            "<t-img-0/>目标设定的致命缺陷",
            TextStyle::default(),
            Some(&original),
        );
        assert!(matches!(translated.first(), Some(Inline::Image(run)) if run.as_ref() == &image));
        assert!(
            matches!(translated.get(1), Some(Inline::Text(run)) if run.text == "目标设定的致命缺陷")
        );
    }

    #[test]
    fn translation_preserves_and_restores_baseline_markers() {
        let footnote_target = PublicationUrl::parse("notes.xhtml#note-4").unwrap();
        let superscript = TextStyle {
            baseline: TextBaseline::Superscript,
            size_scale: 0.75,
            ..TextStyle::default()
        };
        let original = vec![
            Inline::Text(TextRun {
                text: "Meaning".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Text(TextRun {
                text: "4".into(),
                style: superscript,
                link: Some(footnote_target.clone()),
            }),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(translation_text(&block), "Meaning<t-note-1/>");
        assert_eq!(
            replacement_content("??<t-note-23/>", TextStyle::default(), Some(&original)),
            original,
            "Unknown source note identities must never leak into the reading view"
        );
        let marked = replacement_content("含义<sup>4</sup>", TextStyle::default(), Some(&original));
        assert!(matches!(
            marked.as_slice(),
            [Inline::Text(body), Inline::Text(note)]
                if body.text == "含义"
                    && note.text == "4"
                    && note.style.baseline == TextBaseline::Superscript
                    && note.link.as_ref() == Some(&footnote_target)
        ));

        let cached = replacement_content(
            "这是正文。4 然而继续。",
            TextStyle::default(),
            Some(&original),
        );
        assert!(cached.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "4"
                    && run.style.baseline == TextBaseline::Superscript
                    && run.link.as_ref() == Some(&footnote_target)
        )));

        let spaced_cache =
            replacement_content("这是主要优势。 4", TextStyle::default(), Some(&original));
        let rendered = spaced_cache
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => Some(run.text.as_str()),
                Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<String>();
        assert_eq!(rendered, "这是主要优势。4");
        assert!(spaced_cache.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "4"
                    && run.style.baseline == TextBaseline::Superscript
                    && run.link.as_ref() == Some(&footnote_target)
        )));
    }

    #[test]
    fn translation_preserves_structured_math_without_exposing_latex() {
        let first = rebook_publication::MathRun {
            original: None,
            source: rebook_publication::MathSource::from_latex(r"E=mc^2".into()),
            display: false,
            size_scale: 1.0,
        };
        let second = rebook_publication::MathRun {
            original: None,
            source: rebook_publication::MathSource::from_latex(r"\int_0^1 x\,dx".into()),
            display: true,
            size_scale: 1.25,
        };
        let original = vec![
            Inline::Text(TextRun {
                text: "First ".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Math(first.clone()),
            Inline::Text(TextRun {
                text: ", then ".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Math(second.clone()),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(
            translation_text(&block),
            "First <t-math-0/>, then <t-math-1/>"
        );
        assert!(!translation_text(&block).contains("E=mc"));

        let translated = replacement_content(
            "先计算 <t-math-1/>，再使用 <strong><t-math-0/></strong>。",
            TextStyle::default(),
            Some(&original),
        );
        let formulas = translated
            .iter()
            .filter_map(|inline| match inline {
                Inline::Math(run) => Some(run),
                Inline::Ruby(_) | Inline::Text(_) | Inline::Image(_) | Inline::Break => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(formulas, [&second, &first]);
    }

    #[test]
    fn invalid_math_translation_falls_back_to_original_structured_content() {
        let original = vec![
            Inline::Text(TextRun {
                text: "Energy is ".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Math(rebook_publication::MathRun {
                original: None,
                source: rebook_publication::MathSource::from_latex(r"E=mc^2".into()),
                display: false,
                size_scale: 1.0,
            }),
        ];

        assert_eq!(
            replacement_content("能量是 $E=mc^2$", TextStyle::default(), Some(&original),),
            original
        );
    }

    #[test]
    fn cached_formula_placeholders_without_current_source_math_do_not_panic() {
        let original = vec![Inline::Text(TextRun {
            text: "Current paragraph without recognized formulas.".into(),
            style: TextStyle::default(),
            link: None,
        })];
        for text in [
            "译文 <t-math-0/>",
            "<strong><t-math-0/></strong>",
            "<t-math-99/>",
            "<t-math-bad/>",
            "<t-math-0>",
        ] {
            assert_eq!(
                replacement_content(text, TextStyle::default(), Some(&original)),
                original
            );
            assert!(replacement_content(text, TextStyle::default(), Some(&[])).is_empty());
            let content = replacement_content(text, TextStyle::default(), None);
            assert!(matches!(&content[..], [Inline::Text(run)] if run.text == text));
        }
        let mut content = Vec::new();
        append_translated_span(
            &mut content,
            "<t-math-0/>",
            TextStyle::default(),
            &original,
            &[],
            &[],
        );
        assert!(!content.is_empty());
    }

    #[test]
    fn compact_protocol_preserves_legacy_cached_tags() {
        let original = vec![
            Inline::Text(TextRun {
                text: "Value ".into(),
                style: TextStyle {
                    italic: true,
                    keyword_size_scale: Some(0.75),
                    ..Default::default()
                },
                link: None,
            }),
            Inline::Math(rebook_publication::MathRun {
                original: None,
                source: rebook_publication::MathSource::from_latex("x".into()),
                display: false,
                size_scale: 1.0,
            }),
        ];
        let block = TextBlock {
            content: original.clone(),
            kind: TextBlockKind::Paragraph,
            style: Default::default(),
            source: None,
        };
        let compact = translation_text(&block);
        assert!(compact.contains("<t-math-0/>"));
        assert!(compact.contains("<t-italic>"));
        assert!(compact.contains("<t-size"));
        assert!(!compact.contains("torto-"));
        let legacy = compact
            .replace("<t-", "<torto-")
            .replace("</t-", "</torto-");
        assert_eq!(
            replacement_content(&compact, TextStyle::default(), Some(&original)),
            replacement_content(&legacy, TextStyle::default(), Some(&original))
        );
        assert!(validate_translation_math_placeholders(&compact, &legacy).is_ok());
        assert!(validate_translation_footnotes("Text<t-note-1/>", "译文<torto-note-1/>").is_ok());
        assert!(validate_translation_websites("<t-web-0/>", "<torto-web-0/>").is_ok());
        assert!(
            validate_translation_math_placeholders("<t-math-0/>", "<torto-math-0/><t-math-0/>")
                .is_err()
        );
        assert_eq!(
            normalize_legacy_placeholder_tags("https://example.com/torto-note-0"),
            "https://example.com/torto-note-0"
        );
    }

    #[test]
    fn page_marker_only_blocks_are_not_sent_for_translation() {
        let inline = |text: &str| Inline::Text(TextRun {
            text: text.into(), style: Default::default(), link: None,
        });
        let marker = Inline::Text(TextRun {
            text: "xxi.".into(),
            style: TextStyle { inline_role: InlineRole::PageMarker, ..Default::default() },
            link: None,
        });
        let mut block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![marker.clone(), Inline::Break, inline(" ")],
            style: Default::default(),
            source: None,
        };
        assert!(translation_text(&block).trim().is_empty());
        assert_eq!(translatable_text(&block), None);
        block.content.push(inline("A real paragraph."));
        assert_eq!(translatable_text(&block).as_deref(), Some("\n A real paragraph."));
        assert_eq!(block.content[0], marker, "Keep print-page metadata intact");
    }

    #[test]
    fn epub_page_markers_do_not_create_empty_translation_inputs() {
        let base = source();
        let section = rebook_html::parse_section(
            r#"<html xmlns:epub="http://www.idpf.org/2007/ops"><body><section>
            <span id="pxxi" aria-labelledby="vcpxxi" epub:type="pagebreak" role="doc-pagebreak"><span id="vcpxxi" hidden="hidden">xxi.</span></span>
            <h1>Introduction</h1><p>First paragraph.<span id="pxxii" epub:type="pagebreak">xxii.</span> More prose.</p>
            </section></body></html>"#,
            &base.book().sections[0], |_| None,
        ).unwrap();
        let inputs = prepare_translation_inputs(&section, false);
        assert!(!inputs.is_empty());
        assert!(inputs.iter().all(|(input, _)| !input.text.trim().is_empty()), "{inputs:?}");
        assert!(inputs.iter().any(|(input, _)| input.text.contains("Introduction")));
        assert!(inputs.iter().any(|(input, _)| input.text.contains("First paragraph.") && input.text.contains("More prose.")));
        assert!(inputs.iter().all(|(input, _)| !input.text.contains("xxi")));
        assert!(section.anchors.iter().any(|anchor| anchor.fragment == "pxxi"));
    }

    #[test]
    #[ignore = "requires TORTO_TRANSLATION_BOOK pointing to a local book"]
    fn real_library_translation_inputs_are_nonempty() {
        let path = std::env::var_os("TORTO_TRANSLATION_BOOK").expect("Set TORTO_TRANSLATION_BOOK");
        let opened = rebook_formats::open_file(std::path::PathBuf::from(path)).unwrap();
        let source = opened.source();
        for index in 0..source.book().sections.len() {
            let section = source.parse_section(index).unwrap();
            for (input, _) in prepare_translation_inputs(&section, false) {
                assert!(!input.text.trim().is_empty(), "section={index}, block={}, segment={:?}", input.block_index, input.segment_index);
            }
        }
    }

    #[test]
    fn formula_only_blocks_are_not_sent_for_translation() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![Inline::Math(rebook_publication::MathRun {
                original: None,
                source: rebook_publication::MathSource::from_latex(r"\sum_{i=1}^n i".into()),
                display: true,
                size_scale: 1.0,
            })],
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(translatable_text(&block), None);
    }

    #[test]
    fn translated_math_placeholders_must_be_complete_and_unique() {
        assert!(
            validate_translation_math_placeholders(
                "Use <t-math-0/> and <t-math-1/>.",
                "使用 <t-math-1/> 和 <t-math-0/>。"
            )
            .is_ok()
        );
        assert!(
            validate_translation_math_placeholders(
                "Use <t-math-0/> and <t-math-1/>.",
                "使用 <t-math-0/>。"
            )
            .is_err()
        );
        assert!(
            validate_translation_math_placeholders(
                "Use <t-math-0/> and <t-math-1/>.",
                "使用 <t-math-0/>、<t-math-1/> 和 <t-math-1/>。"
            )
            .is_err()
        );
        assert!(
            validate_translation_math_placeholders("Use <t-math-0/>.", "使用 <t-math-0 />。")
                .is_err()
        );
        assert!(
            validate_translation_math_placeholders("No formula.", "无公式 <t-math-0/>。").is_err()
        );
    }

    #[test]
    fn translation_preserves_semantic_baseline_footnote_links() {
        let target = PublicationUrl::parse("chapter.xhtml#note-3").unwrap();
        let original = vec![
            Inline::Text(TextRun {
                text: "Meaning".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Text(TextRun {
                text: "【3】".into(),
                style: TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..TextStyle::default()
                },
                link: Some(target.clone()),
            }),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(translation_text(&block), "Meaning<t-note-1/>");
        let translated = replacement_content(
            "含义<noteref>【3】</noteref>",
            TextStyle::default(),
            Some(&original),
        );
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "【3】"
                    && run.style.link_role == LinkRole::FootnoteReference
                    && run.style.baseline == TextBaseline::Normal
                    && run.link.as_ref() == Some(&target)
        )));
    }

    #[test]
    fn numeric_footnote_placeholder_survives_plain_translation() {
        let target = PublicationUrl::parse("chapter.xhtml#fn1").unwrap();
        let original = vec![
            Inline::Text(TextRun {
                text: "Predictive methods".into(),
                style: Default::default(),
                link: None,
            }),
            Inline::Text(TextRun {
                text: "1".into(),
                style: TextStyle {
                    baseline: TextBaseline::Superscript,
                    ..Default::default()
                },
                link: Some(target.clone()),
            }),
            Inline::Text(TextRun {
                text: " became prevalent in 1970.".into(),
                style: Default::default(),
                link: None,
            }),
        ];
        for translated in [
            "预测输入法<t-note-1/>正逐渐普及，在1970年已有争论。",
            "<em>预测输入法</em><t-note-1/>正逐渐普及，在1970年已有争论。",
        ] {
            let content = replacement_content(translated, TextStyle::default(), Some(&original));
            assert_eq!(content.iter().filter(|inline| matches!(inline, Inline::Text(run) if run.link.as_ref() == Some(&target) && run.text == "1" && run.style.baseline == TextBaseline::Superscript)).count(), 1);
            assert!(
                !content.iter().any(
                    |inline| matches!(inline, Inline::Text(run) if run.text.contains("t-note"))
                )
            );
            assert!(content.iter().any(|inline| matches!(inline, Inline::Text(run) if run.text.contains("1970") && run.style.baseline == TextBaseline::Normal)));
        }
    }

    #[test]
    fn legacy_baseline_matching_never_splits_structural_tokens() {
        for prefix in ["note", "web", "math"] {
            let text = format!("value<t-{prefix}-1/> then 1");
            assert_eq!(
                best_marker_match(&text, "1", 0, 0, text.chars().count()),
                Some(text.len() - 1)
            );
            let only_token = format!("<t-{prefix}-1/>");
            assert_eq!(
                best_marker_match(&only_token, "1", 0, 0, only_token.len()),
                None
            );
        }
    }

    #[test]
    fn stale_translation_without_newly_detected_notes_needs_refresh() {
        let cached = StoredBlockTranslation {
            whole: Some("正文*".into()),
            ..Default::default()
        };
        let mut input = TranslationBlockInput {
            block_index: 0,
            segment_index: None,
            text: "Text*".into(),
        };
        assert!(cached.matches_input(&input));
        input.text = "Text<t-note-1/>".into();
        assert!(!cached.matches_input(&input));
    }

    #[test]
    fn translation_restores_repeated_note_markers_by_source_id() {
        let note = |target: &str| {
            Inline::Text(TextRun {
                text: "*".into(),
                style: TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..Default::default()
                },
                link: Some(PublicationUrl::parse(target).unwrap()),
            })
        };
        let original = vec![note("notes.xhtml#a"), note("notes.xhtml#b")];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: Default::default(),
            source: None,
        };
        let input = translation_text(&block);
        assert_eq!(input, "<t-note-0/><t-note-1/>");
        let translated = "Second<t-note-1/> first<t-note-0/>";
        assert!(validate_translation_footnotes(&input, translated).is_ok());
        let content = replacement_content(translated, TextStyle::default(), Some(&original));
        let links: Vec<_> = content
            .iter()
            .filter_map(|inline| match inline {
                Inline::Text(run) => run.link.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(
            links,
            vec![
                PublicationUrl::parse("notes.xhtml#b").unwrap(),
                PublicationUrl::parse("notes.xhtml#a").unwrap()
            ]
        );
        for invalid in [
            "<t-note-0/>",
            "<t-note-0/><t-note-0/>",
            "<t-note-0/><t-note-2/>",
            "<t-note-x/>",
        ] {
            assert!(
                validate_translation_footnotes(&input, invalid).is_err(),
                "{invalid}"
            );
        }
        assert!(validate_translation_footnotes("Plain", "<t-note-0/>").is_err());
        // Ambiguous legacy markers must never silently link to the first note.
        assert!(
            translated_footnote_link(
                "*",
                TextStyle {
                    link_role: LinkRole::FootnoteReference,
                    ..Default::default()
                },
                &original
            )
            .is_none()
        );
    }

    #[test]
    fn translated_inline_note_ids_keep_styles_and_require_complete_groups() {
        let input = "Body<inlinefootnote id=\"4\">A note</inlinefootnote>";
        let translated = "正文<inlinefootnote id=\"4\">一个<strong>脚注</strong></inlinefootnote>";
        assert!(validate_translation_footnotes(input, translated).is_ok());
        let content = replacement_content(translated, TextStyle::default(), None);
        assert!(content.iter().any(|inline| matches!(inline, Inline::Text(run) if run.text == "脚注" && run.style.bold && run.style.inline_role == InlineRole::Footnote)));
        for invalid in [
            "正文",
            "<inlinefootnote id=\"5\">note</inlinefootnote>",
            "<inlinefootnote id=\"4\">note",
        ] {
            assert!(validate_translation_footnotes(input, invalid).is_err());
        }
    }

    #[test]
    fn translation_preserves_inline_footnote_semantics() {
        let original = vec![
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
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(
            translation_text(&block),
            "Body<inlinefootnote id=\"1\">Inline note</inlinefootnote>"
        );
        let translated = replacement_content(
            "正文<inlinefootnote>行内脚注</inlinefootnote>",
            TextStyle::default(),
            Some(&original),
        );
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "行内脚注"
                    && run.style.inline_role == InlineRole::Footnote
                    && run.link.is_none()
        )));
    }

    #[test]
    fn note_definition_children_are_translated_from_their_source_ranges() {
        let spine = SpineItemId::new("notes").unwrap();
        let href = PublicationUrl::parse("notes.xhtml").unwrap();
        let source_range = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "note-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: spine.clone(),
                node: "note-1".into(),
                text_offset: 15,
            },
        };
        let source: Arc<dyn BookSource> = Arc::new(TestSource {
            book: Book {
                id: PublicationId::new("footnote-translation-test").unwrap(),
                metadata: Metadata::default(),
                cover: None,
                sections: vec![SpineItem {
                    id: spine.clone(),
                    href: href.clone(),
                    media_type: "application/xhtml+xml".into(),
                    linear: true,
                    properties: Vec::new(),
                }],
                table_of_contents: Vec::new(),
            },
            section: Section {
                id: spine,
                href,
                blocks: vec![Block::Note(NoteBlock {
                    kind: NoteBlockKind::Definition,
                    blocks: vec![Block::Text(TextBlock {
                        kind: TextBlockKind::FootnoteDefinition,
                        content: vec![Inline::Text(TextRun {
                            text: "1 Original note".into(),
                            style: TextStyle::default(),
                            link: None,
                        })],
                        style: BlockStyle::default(),
                        source: Some(source_range.clone()),
                    })],
                    source: Some(source_range.clone()),
                })],
                anchors: Vec::new(),
            },
        });
        let overlay = TranslationBookSource::new(source, TranslationMode::Replace);

        let inputs = overlay
            .untranslated_blocks_for_ranges(0, std::slice::from_ref(&source_range))
            .unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].block_index, 0);
        assert_eq!(inputs[0].segment_index, Some(0));
        assert_eq!(inputs[0].text, "1 Original note");

        overlay
            .store_section(
                0,
                &[BlockTranslation {
                    block_index: 0,
                    segment_index: Some(0),
                    text: "1 已翻译脚注".into(),
                }],
            )
            .unwrap();
        overlay.set_enabled(true).unwrap();
        let translated = overlay.parse_section(0).unwrap();
        let Block::Note(note) = &translated.blocks[0] else {
            panic!("expected translated note block");
        };
        let Block::Text(note_text) = &note.blocks[0] else {
            panic!("expected translated note text");
        };
        assert_eq!(text_block_text(note_text), "1已翻译脚注");
    }

    #[test]
    fn translation_preserves_cite_separately_from_ordinary_emphasis() {
        let citation = TextStyle {
            italic: true,
            citation: true,
            ..TextStyle::default()
        };
        let original = vec![
            Inline::Text(TextRun {
                text: "Read ".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Text(TextRun {
                text: "Rolling Stone".into(),
                style: citation,
                link: None,
            }),
            Inline::Text(TextRun {
                text: " today.".into(),
                style: TextStyle::default(),
                link: None,
            }),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(
            translation_text(&block),
            "Read <cite>Rolling Stone</cite> today."
        );
        let translated = replacement_content(
            "阅读<cite>《滚石》</cite>杂志。",
            TextStyle::default(),
            Some(&original),
        );
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "《滚石》" && run.style.citation && run.style.italic
        )));
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text == "阅读" && !run.style.citation && !run.style.italic
        )));
    }

    #[test]
    fn keyword_sizes_round_trip_translation_without_leaking_to_neighbors() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            source: None,
            style: Default::default(),
            content: [Some(0.75), None, Some(1.5)]
                .into_iter()
                .map(|size| {
                    Inline::Text(TextRun {
                        text: "text".into(),
                        link: None,
                        style: TextStyle {
                            keyword_size_scale: size,
                            size_scale: size.unwrap_or(1.0),
                            ..Default::default()
                        },
                    })
                })
                .collect(),
        };
        assert_eq!(
            translation_text(&block),
            "<t-size scale=\"0.75\">text</t-size>text<t-size scale=\"1.5\">text</t-size>"
        );
        let translated = replacement_content(
            "<t-size scale=\"0.75\">小字</t-size>正文<t-size scale=\"1.5\"><em>大字</em></t-size>",
            TextStyle::default(),
            Some(&block.content),
        );
        for (inline, size) in translated.iter().zip([Some(0.75), None, Some(1.5)]) {
            let Inline::Text(run) = inline else {
                panic!("text");
            };
            assert_eq!(run.style.keyword_size_scale, size);
        }
        assert_eq!(translated.len(), 3);
        let legacy = replacement_content("旧译文", TextStyle::default(), Some(&block.content));
        assert!(matches!(&legacy[0], Inline::Text(run) if run.style.keyword_size_scale.is_none()));
        let uniform =
            replacement_content("整段译文", TextStyle::default(), Some(&block.content[..1]));
        assert!(
            matches!(&uniform[0], Inline::Text(run) if run.style.keyword_size_scale == Some(0.75))
        );
    }

    #[test]
    fn compact_size_attributes_restore_original_precision() {
        let scale = 8.0_f32 / 9.0;
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            source: None,
            style: Default::default(),
            content: vec![Inline::Text(TextRun {
                text: "small".into(),
                link: None,
                style: TextStyle {
                    keyword_size_scale: Some(scale),
                    size_scale: scale,
                    ..Default::default()
                },
            })],
        };
        assert_eq!(
            translation_text(&block),
            "<t-size scale=\"0.8889\">small</t-size>"
        );
        let translated = replacement_content(
            "<t-size scale=\"0.8889\">小字</t-size>",
            TextStyle::default(),
            Some(&block.content),
        );
        let Inline::Text(run) = &translated[0] else {
            panic!("text")
        };
        assert_eq!(run.style.size_scale.to_bits(), scale.to_bits());
        assert_eq!(run.style.keyword_size_scale, Some(scale));
        assert_eq!(super::super::numbers::size_attribute(0.000_001), "0.000001");

        // Nearby authored scales can share a compact token. Do not select an
        // arbitrary original style when that token is ambiguous.
        let mut original = block.content.clone();
        let mut other = original[0].clone();
        if let Inline::Text(run) = &mut other {
            run.style.keyword_size_scale = Some(0.88889);
        }
        original.push(other);
        let translated = replacement_content(
            "<t-size scale=\"0.8889\">小字</t-size>",
            TextStyle::default(),
            Some(&original),
        );
        assert!(matches!(&translated[0], Inline::Text(run) if run.style.size_scale == 0.8889));
    }

    #[test]
    fn model_can_omit_typographic_sizes_or_retain_meaningful_sizes() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            source: None,
            style: Default::default(),
            content: vec![Inline::Text(TextRun {
                text: "A.M.".into(),
                link: None,
                style: TextStyle {
                    size_scale: 0.75,
                    inline_size_scale: Some(0.75),
                    ..Default::default()
                },
            })],
        };
        assert!(translation_text(&block).contains("<t-size scale=\"0.75\">A.M.</t-size>"));
        let plain = replacement_content("凌晨", TextStyle::default(), Some(&block.content));
        assert!(
            plain.iter().flat_map(Inline::text_runs).all(|run| run
                .style
                .inline_size_scale
                .is_none()
                && run.style.size_scale == 1.0)
        );
        let sized = replacement_content(
            "<t-size scale=\"0.75\">特殊符号</t-size>",
            TextStyle::default(),
            Some(&block.content),
        );
        assert!(
            sized
                .iter()
                .flat_map(Inline::text_runs)
                .all(|run| run.style.size_scale == 0.75)
        );
    }

    #[test]
    fn translation_preserves_local_size_ratios_without_applying_block_sizes() {
        let base = 8.0 / 9.0;
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            source: None,
            style: Default::default(),
            content: [
                ("body", base, Some(base), None),
                ("small", base * 0.85, Some(base), Some(0.85)),
                ("tiny", base * 0.5, None, Some(0.5)),
            ]
            .into_iter()
            .map(
                |(text, size_scale, keyword_size_scale, inline_size_scale)| {
                    Inline::Text(TextRun {
                        text: text.into(),
                        link: None,
                        style: TextStyle {
                            size_scale,
                            keyword_size_scale,
                            inline_size_scale,
                            ..Default::default()
                        },
                    })
                },
            )
            .collect(),
        };
        let markup = translation_text(&block);
        assert_eq!(
            markup,
            "<t-size scale=\"0.8889\">body</t-size><t-size scale=\"0.7556\">small</t-size><t-size scale=\"0.4444\">tiny</t-size>"
        );
        let translated = replacement_content(&markup, TextStyle::default(), Some(&block.content));
        for (original, translated) in block.content.iter().zip(&translated) {
            let (Inline::Text(original), Inline::Text(translated)) = (original, translated) else {
                panic!("text");
            };
            assert_eq!(
                original.style.inline_size_scale,
                translated.style.inline_size_scale
            );
            assert_eq!(
                original.style.size_scale.to_bits(),
                translated.style.size_scale.to_bits()
            );
        }
        assert_eq!(translated.len(), 3);
        let legacy = replacement_content(
            "unmarked translation",
            TextStyle::default(),
            Some(&block.content),
        );
        assert!(matches!(&legacy[0], Inline::Text(run) if run.style.inline_size_scale.is_none()));
    }

    #[test]
    fn translation_keeps_em_i_and_presentation_italic_as_distinct_marks() {
        let emphasis = TextStyle {
            italic: true,
            emphasis: true,
            ..TextStyle::default()
        };
        let alternate_voice = TextStyle {
            italic: true,
            alternate_voice: true,
            ..TextStyle::default()
        };
        let presentation_italic = TextStyle {
            italic: true,
            ..TextStyle::default()
        };
        let original = vec![
            Inline::Text(TextRun {
                text: "emphasis".into(),
                style: emphasis,
                link: None,
            }),
            Inline::Text(TextRun {
                text: " alternate".into(),
                style: alternate_voice,
                link: None,
            }),
            Inline::Text(TextRun {
                text: " visual".into(),
                style: presentation_italic,
                link: None,
            }),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };

        assert_eq!(
            translation_text(&block),
            "<em>emphasis</em><i> alternate</i><t-italic> visual</t-italic>"
        );
        let translated = replacement_content(
            "<em>强调</em><i>术语</i><t-italic>视觉斜体</t-italic>",
            TextStyle::default(),
            Some(&original),
        );
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run) if run.text == "强调" && run.style.emphasis && run.style.italic
        )));
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "术语" && run.style.alternate_voice && run.style.italic
        )));
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "视觉斜体"
                    && !run.style.emphasis
                    && !run.style.alternate_voice
                    && !run.style.citation
                    && run.style.italic
        )));
    }

    #[test]
    fn translation_scopes_bold_and_italic_to_the_corresponding_text() {
        let emphasized = TextStyle {
            bold: true,
            italic: true,
            ..TextStyle::default()
        };
        let superscript = TextStyle {
            baseline: TextBaseline::Superscript,
            size_scale: 0.75,
            ..TextStyle::default()
        };
        let original = vec![
            Inline::Text(TextRun {
                text: "Look at this sentence".into(),
                style: emphasized,
                link: None,
            }),
            Inline::Text(TextRun {
                text: ". The rest is normal.".into(),
                style: TextStyle::default(),
                link: None,
            }),
            Inline::Text(TextRun {
                text: "54".into(),
                style: superscript,
                link: None,
            }),
        ];
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: original.clone(),
            style: BlockStyle::default(),
            source: None,
        };
        assert_eq!(
            translation_text(&block),
            "<strong><t-italic>Look at this sentence</t-italic></strong>. The rest is normal.<sup>54</sup>"
        );

        let translated = replacement_content(
            "<strong><t-italic>看看这个句子</t-italic></strong>。其余内容正常。<sup>54</sup>",
            emphasized,
            Some(&original),
        );
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "看看这个句子" && run.style.bold && run.style.italic
        )));
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "。其余内容正常。" && !run.style.bold && !run.style.italic
        )));
        assert!(translated.iter().any(|inline| matches!(
            inline,
            Inline::Text(run)
                if run.text == "54" && run.style.baseline == TextBaseline::Superscript
        )));

        let cached = replacement_content(
            "看看这个句子。其余内容正常。<sup>54</sup>",
            emphasized,
            Some(&original),
        );
        assert!(cached.iter().all(|inline| match inline {
            Inline::Text(run) => !run.style.bold && !run.style.italic,
            Inline::Ruby(_) | Inline::Math(_) | Inline::Image(_) | Inline::Break => true,
        }));
    }

    #[test]
    fn split_heading_translation_keeps_block_ids_and_composes_replace_and_bilingual_views() {
        use rebook_layout::{
            LayoutEngine, LayoutViewport, PageItem, ReaderStyle, ReaderTypesetting, SpreadMode,
        };
        let inner = source();
        let mut section = inner.parse_section(0).unwrap();
        let Block::Text(mut ordinal) = section.blocks.remove(0) else {
            unreachable!()
        };
        ordinal.kind = TextBlockKind::HeadingOrdinal(1);
        ordinal.content = vec![Inline::Text(TextRun {
            text: "2".into(),
            style: TextStyle::default(),
            link: None,
        })];
        ordinal.source.as_mut().unwrap().end.text_offset = 1;
        let mut title = ordinal.clone();
        title.kind = TextBlockKind::Heading(1);
        title.content = vec![Inline::Text(TextRun {
            text: "Formal Models".into(),
            style: TextStyle::default(),
            link: None,
        })];
        title.source.as_mut().unwrap().start.node = "title".into();
        title.source.as_mut().unwrap().end.node = "title".into();
        title.source.as_mut().unwrap().end.text_offset = 13;
        let title_source = title.source.clone();
        section.blocks = vec![Block::Text(ordinal), Block::Text(title)];
        let source = TranslationBookSource::new(
            Arc::new(TestSource {
                book: inner.book().clone(),
                section,
            }),
            TranslationMode::Bilingual,
        );
        let inputs = source.translatable_blocks(0).unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].block_index, 1);
        source.set_target_language("简体中文").unwrap();
        source
            .store_section(
                0,
                &[BlockTranslation {
                    block_index: 1,
                    segment_index: None,
                    text: "形式模型".into(),
                }],
            )
            .unwrap();
        source.set_enabled(true).unwrap();
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            spread: SpreadMode::Single,
            ..Default::default()
        };
        for mode in [TranslationMode::Bilingual, TranslationMode::Replace] {
            source.set_mode(mode).unwrap();
            let section = source.parse_section(0).unwrap();
            assert!(matches!(&section.blocks[1], Block::Text(t) if t.source == title_source));
            let result = LayoutEngine::new()
                .layout_section(
                    &source,
                    &section,
                    LayoutViewport::new(800, 600).unwrap(),
                    &style,
                )
                .unwrap();
            let texts: Vec<_> = result
                .pages
                .iter()
                .flat_map(|p| &p.items)
                .filter_map(|item| {
                    if let PageItem::Text(text) = item {
                        Some(text.text.as_ref())
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(
                texts,
                if mode == TranslationMode::Bilingual {
                    vec!["2 Formal Models", "2 形式模型"]
                } else {
                    vec!["2 形式模型"]
                }
            );
        }
        // Old cached numeric translations remain usable without new requests.
        source
            .store_section(
                0,
                &[
                    BlockTranslation {
                        block_index: 0,
                        segment_index: None,
                        text: "2".into(),
                    },
                    BlockTranslation {
                        block_index: 1,
                        segment_index: None,
                        text: "形式模型".into(),
                    },
                ],
            )
            .unwrap();
        source.set_mode(TranslationMode::Bilingual).unwrap();
        let section = source.parse_section(0).unwrap();
        assert_eq!(section.blocks.len(), 4);
        let result = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(800, 600).unwrap(),
                &style,
            )
            .unwrap();
        let texts: Vec<_> = result.pages[0]
            .items
            .iter()
            .filter_map(|item| {
                if let PageItem::Text(t) = item {
                    Some(t.text.as_ref())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(texts, ["2 Formal Models", "2 形式模型"]);
    }

    #[test]
    fn toggles_between_original_replace_and_bilingual_views() {
        let source = TranslationBookSource::new(source(), TranslationMode::Replace);
        source.set_target_language("简体中文").unwrap();
        source
            .store_section(
                0,
                &[BlockTranslation {
                    block_index: 0,
                    segment_index: None,
                    text: "你好".into(),
                }],
            )
            .unwrap();

        assert_eq!(
            block_text(&source.parse_section(0).unwrap().blocks[0]),
            "Hello"
        );

        source.set_enabled(true).unwrap();
        let replaced = source.parse_section(0).unwrap();
        assert_eq!(replaced.blocks.len(), 1);
        assert_eq!(block_text(&replaced.blocks[0]), "你好");
        assert!(matches!(&replaced.blocks[0], Block::Text(block) if block.source.is_some()));
        assert!(matches!(
            &replaced.blocks[0],
            Block::Text(block) if block.source.as_ref().unwrap().end.text_offset == 5
        ));

        source.set_mode(TranslationMode::Bilingual).unwrap();
        let bilingual = source.parse_section(0).unwrap();
        assert_eq!(bilingual.blocks.len(), 2);
        assert_eq!(block_text(&bilingual.blocks[0]), "Hello");
        assert_eq!(block_text(&bilingual.blocks[1]), "你好");
        let display_system = |block: &Block| match block {
            Block::Text(text) => text.content.iter().find_map(|inline| match inline {
                Inline::Text(run) => run.style.display_writing_system,
                _ => None,
            }),
            _ => None,
        };
        assert_eq!(display_system(&bilingual.blocks[0]), None);
        assert_eq!(
            display_system(&bilingual.blocks[1]),
            Some(rebook_publication::WritingSystem::Cjk)
        );
        assert!(matches!(&bilingual.blocks[1], Block::Text(block) if block.source.is_none()));
    }

    #[test]
    fn quote_translation_preserves_body_and_attribution_roles() {
        let block = |kind, value: &str| TextBlock {
            kind,
            content: vec![Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle::default(),
                link: None,
            })],
            style: BlockStyle::default(),
            source: None,
        };
        let quote = QuoteBlock {
            body: vec![block(TextBlockKind::Blockquote, "Quoted prose")],
            attribution: Some(block(TextBlockKind::QuoteAttribution, "The source")),
            source: None,
        };
        let translations = HashMap::from([(0, "引用正文".into()), (1, "引用来源".into())]);

        let translated = translated_quote(quote, &translations, TranslationMode::Replace);

        assert_eq!(translation_text(&translated.body[0]), "引用正文");
        let attribution = translated
            .attribution
            .expect("attribution should remain attached");
        assert_eq!(attribution.kind, TextBlockKind::QuoteAttribution);
        assert_eq!(translation_text(&attribution), "引用来源");
    }

    #[test]
    fn visible_window_requests_only_missing_blocks_and_batches_merge_immediately() {
        let original = source();
        let book = original.book().clone();
        let mut section = original.parse_section(0).unwrap();
        let mut hidden = section.blocks[0].clone();
        let Block::Text(hidden) = &mut hidden else {
            unreachable!();
        };
        hidden.content = vec![Inline::Text(TextRun {
            text: "Hidden".into(),
            style: TextStyle::default(),
            link: None,
        })];
        let hidden_source = hidden.source.as_mut().unwrap();
        hidden_source.start.node = "p-2".into();
        hidden_source.end.node = "p-2".into();
        hidden_source.end.text_offset = 6;
        section.blocks.push(Block::Text(hidden.clone()));
        let source = TranslationBookSource::new(
            Arc::new(TestSource { book, section }),
            TranslationMode::Replace,
        );
        let visible = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p-1".into(),
                text_offset: 1,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p-1".into(),
                text_offset: 4,
            },
        };

        let pending = source
            .untranslated_blocks_for_ranges(0, std::slice::from_ref(&visible))
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].block_index, 0);
        source
            .store_batch(
                0,
                &[BlockTranslation {
                    block_index: 0,
                    segment_index: None,
                    text: "你好".into(),
                }],
            )
            .unwrap();

        assert!(
            source
                .untranslated_blocks_for_ranges(0, &[visible])
                .unwrap()
                .is_empty()
        );
        source.set_enabled(true).unwrap();
        assert_eq!(
            block_text(&source.parse_section(0).unwrap().blocks[0]),
            "你好"
        );
    }

    #[test]
    fn figure_captions_are_translated_without_detaching_them_from_the_image() {
        let figure = FigureBlock {
            body: Vec::new(),
            images: Vec::new(),
            captions: vec![TextBlock {
                kind: TextBlockKind::Caption,
                content: vec![Inline::Text(TextRun {
                    text: "Original caption".into(),
                    style: TextStyle::default(),
                    link: None,
                })],
                style: BlockStyle::default(),
                source: None,
            }],
            caption_position: Default::default(),
            style: BlockStyle::default(),
            source: None,
        };
        let section = Section {
            id: SpineItemId::new("figure-section").unwrap(),
            href: PublicationUrl::parse("figure.xhtml").unwrap(),
            blocks: vec![Block::Figure(figure.clone())],
            anchors: Vec::new(),
        };
        assert_eq!(
            translatable_blocks(&section, false),
            vec![TranslationBlockInput {
                block_index: 0,
                segment_index: Some(0),
                text: "Original caption".into(),
            }]
        );

        let translations = HashMap::from([(0, "翻译图注".to_owned())]);
        let replaced = translated_figure(figure.clone(), &translations, TranslationMode::Replace);
        assert_eq!(text_block_text(&replaced.captions[0]), "翻译图注");

        let bilingual = translated_figure(figure, &translations, TranslationMode::Bilingual);
        assert_eq!(
            text_block_text(&bilingual.captions[0]),
            "Original caption\n翻译图注"
        );
    }

    #[test]
    fn inferred_media_roles_and_table_focus_survive_replace_and_bilingual_translation() {
        let base=source();
        let section=rebook_html::parse_section("<html><body><div><img src='x.png'/><p>Figure 1. Diagram</p><p>Explanation inside the figure.</p><p>© Original author</p></div><figure><figcaption><p><a href='#mention' role='doc-backlink'>TABLE 2.1</a> Results</p></figcaption><table><tr><td>Value</td><td>42</td></tr></table></figure><p id='mention'>After.</p></body></html>",&base.book().sections[0],|_|None).unwrap();
        for mode in [TranslationMode::Replace,TranslationMode::Bilingual] {
            let overlay=TranslationBookSource::new(Arc::new(TestSource {book:base.book().clone(),section:section.clone()}),mode);
            overlay.set_enabled(true).unwrap();overlay.set_target_language("简体中文").unwrap();
            let inputs=overlay.translatable_blocks(0).unwrap();
            let translations=inputs.iter().enumerate().map(|(i,input)|BlockTranslation {
                block_index:input.block_index,segment_index:input.segment_index,
                text:if input.text.starts_with('©') {"© 译者".into()} else {format!("译文{i}")},
            }).collect::<Vec<_>>();
            overlay.store_batch(0,&translations).unwrap();
            let translated=overlay.parse_section(0).unwrap();
            for (original,translated) in section.blocks.iter().zip(&translated.blocks) {
                let original=original.text_blocks().map(|t|(t.kind,t.source.clone())).collect::<Vec<_>>();
                assert_eq!(original,translated.text_blocks().map(|t|(t.kind,t.source.clone())).collect::<Vec<_>>());
            }
            assert_eq!(crate::focus_content::units(&translated.blocks,true).len(),3);
            assert!(crate::focus_content::is_body(&translated.blocks[1],true));
        }
    }

    #[test]
    fn structured_figure_translation_keeps_child_sources_and_target_language() {
        let base = source();
        let descriptor = &base.book().sections[0];
        let section=rebook_html::parse_section("<html><body><div><p id='body'>An example.</p><ol><li><p>A list item.</p></li></ol></div><p>Figure 4.3 Example</p><p>Source: Authors.</p></body></html>",descriptor,|_|None).unwrap();
        let source = TranslationBookSource::new(
            Arc::new(TestSource {
                book: base.book().clone(),
                section: section.clone(),
            }),
            TranslationMode::Replace,
        );
        source.set_enabled(true).unwrap();
        source.set_target_language("简体中文").unwrap();
        let inputs = source.translatable_blocks(0).unwrap();
        assert_eq!(inputs.len(), 4);
        let translations: Vec<_> = inputs
            .iter()
            .enumerate()
            .map(|(i, input)| BlockTranslation {
                block_index: input.block_index,
                segment_index: input.segment_index,
                text: format!("译文{i}"),
            })
            .collect();
        source.store_batch(0, &translations).unwrap();
        let translated = source.parse_section(0).unwrap();
        let Block::Figure(figure) = &translated.blocks[0] else {
            panic!("figure")
        };
        let original: Vec<_> = section.blocks[0].text_blocks().collect();
        for (i, text) in figure.text_blocks().enumerate() {
            assert_eq!(text_block_text(text), format!("译文{i}"));
            assert_eq!(text.source, original[i].source);
            assert!(
                text.content
                    .iter()
                    .flat_map(Inline::text_runs)
                    .all(|r| r.style.display_writing_system
                        == Some(rebook_publication::WritingSystem::Cjk))
            );
        }
    }

    #[test]
    fn translates_fixed_page_text_layers_for_text_based_pdfs() {
        let source =
            TranslationBookSource::new_fixed_page(fixed_page_source(), TranslationMode::Bilingual);
        let blocks = source.translatable_blocks(0).unwrap();
        assert_eq!(
            blocks,
            [TranslationBlockInput {
                block_index: 0,
                segment_index: Some(0),
                text: "Hello PDF".into(),
            }]
        );
        source
            .store_section(
                0,
                &[BlockTranslation {
                    block_index: 0,
                    segment_index: Some(0),
                    text: "你好，PDF".into(),
                }],
            )
            .unwrap();
        source.set_enabled(true).unwrap();

        let replaced = source.parse_section(0).unwrap();
        assert_eq!(replaced.blocks.len(), 1);
        assert!(matches!(
            &replaced.blocks[0],
            Block::Image(image)
                if image.text_layer.as_ref().unwrap().replacement.as_ref().unwrap().segments[0].text == "你好，PDF"
        ));
        assert!(matches!(
            &replaced.blocks[0],
            Block::Image(image) if image.source.as_ref().unwrap().end.text_offset == 9
        ));

        source.set_mode(TranslationMode::Bilingual).unwrap();
        let bilingual = source.parse_section(0).unwrap();
        assert_eq!(bilingual.blocks.len(), 1);
        assert!(matches!(&bilingual.blocks[0], Block::Image(_)));
        assert!(matches!(
            &bilingual.blocks[0],
            Block::Image(image)
                if image.text_layer.as_ref().unwrap().replacement.as_ref().unwrap().segments[0].text == "你好，PDF"
        ));
    }

    #[test]
    fn table_captions_translate_in_reading_order_and_preserve_roles() {
        let base = source();
        let section = rebook_html::parse_section(
            "<html><body><div class='table'><p>Table 1. Values</p><table><tr><td>Value</td></tr></table><p>NOTE: Rounded.</p></div></body></html>",
            &base.book().sections[0], |_| None,
        ).unwrap();
        let inputs = translatable_blocks(&section, false);
        assert_eq!(inputs.len(), 3);
        assert_eq!(
            inputs
                .iter()
                .map(|input| input.segment_index)
                .collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(2)]
        );
        let Block::Table(table) = &section.blocks[0] else {
            panic!()
        };
        let ranges = table
            .text_blocks()
            .map(|text| text.source.clone())
            .collect::<Vec<_>>();
        let translations = HashMap::from([
            (0, "表 1 数据".into()),
            (1, "数值".into()),
            (2, "注：已取整。".into()),
        ]);
        for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
            let translated = super::translated_table(table.clone(), &translations, mode);
            assert_eq!(translated.before[0].kind, TextBlockKind::Caption);
            assert_eq!(translated.after[0].kind, TextBlockKind::Paragraph);
            assert_eq!(
                translated
                    .text_blocks()
                    .map(|text| text.source.clone())
                    .collect::<Vec<_>>(),
                ranges
            );
            assert!(text_block_text(&translated.before[0]).contains("数据"));
            assert!(text_block_text(&translated.rows[0].cells[0].text).contains("数值"));
        }
    }

    #[test]
    fn marked_table_title_translation_keeps_original_segment_ids_and_source_ranges() {
        let base = source();
        let section = rebook_html::parse_section(
            "<html><body><div class='table'><p>TABLE 3.1</p><table><thead><tr><td colspan='2'><p class='table'>Benchmark phenomena</p></td></tr><tr><td>Category</td><td>Description</td></tr></thead><tr><td>Learning</td><td>Measured effects</td></tr></table><p>NOTE: Rounded.</p></div></body></html>",
            &base.book().sections[0], |_| None,
        ).unwrap();
        let inputs = translatable_blocks(&section, false);
        assert_eq!(
            inputs
                .iter()
                .map(|input| input.segment_index)
                .collect::<Vec<_>>(),
            (0..7).map(Some).collect::<Vec<_>>()
        );
        let Block::Table(table) = &section.blocks[0] else {
            panic!()
        };
        let ranges = table
            .text_blocks()
            .map(|text| text.source.clone())
            .collect::<Vec<_>>();
        let translations = HashMap::from([(0, "表 3.1".into()), (1, "基准现象".into())]);
        for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
            let translated = super::translated_table(table.clone(), &translations, mode);
            assert_eq!(translated.rows.len(), table.rows.len());
            assert_eq!(
                translated.rows[0].cells[0].text.kind,
                TextBlockKind::Caption
            );
            assert_eq!(
                translated
                    .text_blocks()
                    .map(|text| text.source.clone())
                    .collect::<Vec<_>>(),
                ranges
            );
            assert!(text_block_text(&translated.rows[0].cells[0].text).contains("基准现象"));
            assert_eq!(
                text_block_text(&translated.rows[1].cells[0].text),
                "Category"
            );
            let translated_section = rebook_publication::Section {
                blocks: vec![Block::Table(translated)],
                ..section.clone()
            };
            assert_eq!(
                translatable_blocks(&translated_section, false)
                    .iter()
                    .map(|input| input.segment_index)
                    .collect::<Vec<_>>(),
                inputs
                    .iter()
                    .map(|input| input.segment_index)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn translates_ocr_reflow_table_cells_and_matches_their_visible_ranges() {
        let base = source();
        let book = base.book().clone();
        let descriptor = book.sections[0].clone();
        let section = rebook_html::parse_section(
            "<html><body><table><tr><td>Hello</td><td>World</td></tr></table></body></html>",
            &descriptor,
            |_| None,
        )
        .unwrap();
        let visible = match &section.blocks[0] {
            Block::Table(table) => table.rows[0].cells[0].text.source.clone().unwrap(),
            _ => panic!("expected table"),
        };
        let source = TranslationBookSource::new(
            Arc::new(TestSource { book, section }),
            TranslationMode::Replace,
        );
        let pending = source
            .untranslated_blocks_for_ranges(0, &[visible])
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].segment_index, Some(0));
        source
            .store_section(
                0,
                &[BlockTranslation {
                    block_index: 0,
                    segment_index: Some(0),
                    text: "你好".into(),
                }],
            )
            .unwrap();
        source.set_enabled(true).unwrap();
        let section = source.parse_section(0).unwrap();
        let Block::Table(table) = &section.blocks[0] else {
            panic!("expected translated table");
        };
        assert_eq!(text_block_text(&table.rows[0].cells[0].text), "你好");
        assert_eq!(text_block_text(&table.rows[0].cells[1].text), "World");
    }

    #[test]
    fn fixed_page_segments_split_lines_and_large_horizontal_gaps() {
        let layer = FixedPageTextLayer {
            width: 200.0,
            height: 100.0,
            text: "left right\nnext".into(),
            spans: vec![
                FixedPageTextSpan {
                    char_range: 0..4,
                    rect: FixedPageTextRect {
                        x: 10.0,
                        y: 10.0,
                        width: 20.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: 5..10,
                    rect: FixedPageTextRect {
                        x: 120.0,
                        y: 10.0,
                        width: 25.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: 11..15,
                    rect: FixedPageTextRect {
                        x: 10.0,
                        y: 30.0,
                        width: 24.0,
                        height: 10.0,
                    },
                },
            ],
            replacement: None,
        };

        let segments = fixed_page_text_segments(&layer);

        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].text, "left");
        assert_eq!(segments[1].text, "right");
        assert_eq!(segments[2].text, "next");
        assert!(segments[0].rect.x + segments[0].rect.width < segments[1].rect.x);
    }

    #[test]
    fn fixed_page_groups_merge_wrapped_lines_and_restore_hyphenation() {
        let text = "The result is rough-\nly correct.\nNext heading";
        let first_end = text.find('\n').unwrap();
        let second_start = first_end + 1;
        let second_end = text[second_start..].find('\n').unwrap() + second_start;
        let third_start = second_end + 1;
        let first_end_offset = u64::try_from(first_end).unwrap();
        let second_start_offset = u64::try_from(second_start).unwrap();
        let second_end_offset = u64::try_from(second_end).unwrap();
        let third_start_offset = u64::try_from(third_start).unwrap();
        let text_end_offset = u64::try_from(text.len()).unwrap();
        let layer = FixedPageTextLayer {
            width: 240.0,
            height: 140.0,
            text: text.into(),
            spans: vec![
                FixedPageTextSpan {
                    char_range: 0..first_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 20.0,
                        width: 150.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: second_start_offset..second_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 33.0,
                        width: 82.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: third_start_offset..text_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 70.0,
                        width: 90.0,
                        height: 10.0,
                    },
                },
            ],
            replacement: None,
        };

        let groups = fixed_page_text_groups(&layer);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].text, "The result is roughly correct.");
        assert_eq!(groups[1].text, "Next heading");
        assert!(groups[0].rect.height > 20.0);
    }

    #[test]
    fn fixed_page_groups_do_not_span_across_figure_wraps() {
        let text = "Narrow first line\nnarrow second line\nfull width after figure";
        let first_end = text.find('\n').unwrap();
        let second_start = first_end + 1;
        let second_end = text[second_start..].find('\n').unwrap() + second_start;
        let third_start = second_end + 1;
        let first_end_offset = u64::try_from(first_end).unwrap();
        let second_start_offset = u64::try_from(second_start).unwrap();
        let second_end_offset = u64::try_from(second_end).unwrap();
        let third_start_offset = u64::try_from(third_start).unwrap();
        let text_end_offset = u64::try_from(text.len()).unwrap();
        let layer = FixedPageTextLayer {
            width: 240.0,
            height: 120.0,
            text: text.into(),
            spans: vec![
                FixedPageTextSpan {
                    char_range: 0..first_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 20.0,
                        width: 90.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: second_start_offset..second_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 33.0,
                        width: 92.0,
                        height: 10.0,
                    },
                },
                FixedPageTextSpan {
                    char_range: third_start_offset..text_end_offset,
                    rect: FixedPageTextRect {
                        x: 20.0,
                        y: 46.0,
                        width: 190.0,
                        height: 10.0,
                    },
                },
            ],
            replacement: None,
        };

        let groups = fixed_page_text_groups(&layer);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].text, "Narrow first line narrow second line");
        assert_eq!(groups[1].text, "full width after figure");
    }
}

pub(super) fn citation_ids(text: &str) -> Result<Vec<u32>, String> {
    if !text.contains("<citation") && !text.contains("</citation") {
        return Ok(Vec::new());
    }
    if text.contains("<citation id=\"0\">") {
        return Err(
            "Citation ID 0 is invalid; IDs must be positive and already present in the source"
                .into(),
        );
    }
    let styled =
        parse_inline_style_markup(text, TextStyle::default()).ok_or("Invalid citation markup")?;
    if styled
        .iter()
        .any(|(value, _)| value.contains("<citation") || value.contains("</citation"))
    {
        return Err("Malformed citation markup".into());
    }
    let mut ids = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<citation id=\"") {
        rest = &rest[start + "<citation id=\"".len()..];
        let end = rest.find("\">").ok_or("Invalid citation ID")?;
        let id = rest[..end]
            .parse::<u32>()
            .map_err(|_| "Invalid citation ID")?;
        if id == 0 {
            return Err("Citation ID must be positive".into());
        }
        if ids.contains(&id) {
            return Err(format!("Duplicate citation ID: {id}"));
        }
        if !styled
            .iter()
            .any(|(value, style)| style.inline_citation == id && !value.trim().is_empty())
        {
            return Err(format!("Empty citation content for ID: {id}"));
        }
        ids.push(id);
        rest = &rest[end + 2..];
    }
    ids.sort_unstable();
    Ok(ids)
}

pub(super) fn validate_translation_citations(source: &str, translated: &str) -> Result<(), String> {
    let expected =
        citation_ids(source).map_err(|reason| format!("Invalid source citation tags: {reason}"))?;
    let actual = citation_ids(translated)
        .map_err(|reason| format!("Invalid translated citation tags: {reason}"))?;
    if expected != actual {
        let missing: Vec<_> = expected.iter().filter(|id| !actual.contains(id)).collect();
        let unexpected: Vec<_> = actual.iter().filter(|id| !expected.contains(id)).collect();
        return Err(format!(
            "Citation ID mismatch: missing={missing:?}, unexpected={unexpected:?}; expected={expected:?}, actual={actual:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod citation_translation_tests {
    use super::*;

    #[test]
    fn citation_tags_group_style_runs_and_restore_with_footnotes() {
        let run = |value: &str, id, bold| {
            Inline::Text(TextRun {
                text: value.into(),
                style: TextStyle {
                    inline_citation: id,
                    bold,
                    ..Default::default()
                },
                link: None,
            })
        };
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            content: vec![
                run("Claim ", 0, false),
                run("(e.g., ", 1, false),
                run("Smith, 2020)", 1, true),
                run(" follows.", 0, false),
            ],
            source: None,
            style: Default::default(),
        };
        let input = translation_text(&block);
        assert_eq!(input.matches("<citation id=").count(), 1);
        let translated = "Claim <citation id=\"1\">(for example, <strong>Smith, 2020</strong>)</citation><noteref>4</noteref> follows.";
        assert!(validate_translation_citations(&input, translated).is_ok());
        let content = replacement_content(translated, TextStyle::default(), Some(&block.content));
        assert!(
            content
                .iter()
                .any(|i| matches!(i,Inline::Text(r) if r.style.inline_citation==1 && r.style.bold))
        );
        assert!(content.iter().any(|i| matches!(i,Inline::Text(r) if r.style.link_role==LinkRole::FootnoteReference && r.style.inline_citation==0)));
        assert!(content.iter().any(|i| matches!(i,Inline::Text(r) if r.text.contains("follows") && r.style.inline_citation==0)));
        assert!(
            !content
                .iter()
                .any(|i| matches!(i,Inline::Text(r) if r.text.contains("<citation")))
        );
    }

    #[test]
    fn citation_validation_rejects_lost_duplicate_invented_and_malformed_ids() {
        let input = "<citation id=\"1\">Smith 2020</citation>";
        for invalid in [
            "Smith 2020",
            "<citation id=\"2\">Smith 2020</citation>",
            "<citation id=\"1\">Smith</citation><citation id=\"1\">2020</citation>",
            "<citation id=\"1\"></citation>",
            "<citation id=\"1\">Smith",
            "<citation id=\"1\"><citation id=\"2\">Smith</citation></citation>",
            "<citation id=\"0\">Smith</citation>",
            "<citation id=\"oops\">Smith</citation>",
        ] {
            assert!(
                validate_translation_citations(input, invalid).is_err(),
                "{invalid}"
            );
        }
        assert!(validate_translation_citations("Plain text", input).is_err());
        assert!(validate_translation_citations("Plain text", "Translated text").is_ok());
    }
}

fn web_placeholder_ids(text: &str) -> Result<Vec<usize>, String> {
    let normalized = normalize_legacy_placeholder_tags(text);
    let text = normalized.as_ref();
    let mut rest = text;
    let mut ids = Vec::new();
    while let Some(start) = rest.find("<t-web-") {
        rest = &rest[start + "<t-web-".len()..];
        let end = rest.find("/>").ok_or("Malformed website placeholder")?;
        let id = rest[..end]
            .parse::<usize>()
            .map_err(|_| "Invalid website placeholder ID")?;
        if ids.contains(&id) {
            return Err("Duplicate website placeholder".into());
        }
        ids.push(id);
        rest = &rest[end + 2..];
    }
    ids.sort_unstable();
    Ok(ids)
}
pub(super) fn validate_translation_websites(source: &str, translated: &str) -> Result<(), String> {
    if web_placeholder_ids(source)? != web_placeholder_ids(translated)? {
        return Err("Website placeholders must be preserved exactly".into());
    }
    Ok(())
}

#[cfg(test)]
mod website_translation_tests {
    use super::*;
    #[test]
    fn website_targets_survive_translation_placeholders() {
        let block = TextBlock {
            kind: TextBlockKind::Paragraph,
            style: Default::default(),
            source: None,
            content: vec![Inline::Text(TextRun {
                text: "Our site".into(),
                style: Default::default(),
                link: PublicationUrl::website("example.com/path?q=1#part"),
            })],
        };
        let input = translation_text(&block);
        assert_eq!(input, "<t-web-0/>");
        assert!(validate_translation_websites(&input, "See <t-web-0/>").is_ok());
        assert!(validate_translation_websites(&input, "See site").is_err());
        let result =
            replacement_content("See <t-web-0/>", TextStyle::default(), Some(&block.content));
        assert!(result.iter().any(|i|matches!(i,Inline::Text(r) if r.link.as_ref().and_then(PublicationUrl::website_url)==Some("https://example.com/path?q=1#part"))));
    }
}

/// IDs refer to source inline positions, never to the displayed paragraph number.
pub(super) fn validate_translation_footnotes(source: &str, translated: &str) -> Result<(), String> {
    fn ids(text: &str) -> Result<Vec<(bool, usize)>, String> {
        let normalized = normalize_legacy_placeholder_tags(text);
        let text = normalized.as_ref();
        let mut ids = Vec::new();
        for (inline, prefix, suffix) in [
            (false, "<t-note-", "/>"),
            (true, "<inlinefootnote id=\"", "\">"),
        ] {
            let mut rest = text;
            while let Some(start) = rest.find(prefix) {
                rest = &rest[start + prefix.len()..];
                let end = rest.find(suffix).ok_or("Malformed footnote ID")?;
                let id = rest[..end]
                    .parse::<usize>()
                    .map_err(|_| "Invalid footnote ID")?;
                ids.push((inline, id));
                rest = &rest[end + suffix.len()..];
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
    let expected = ids(source)?;
    let actual = ids(translated)?;
    let changed_legacy_tags = ["<noteref>", "<inlinefootnote>"]
        .iter()
        .any(|tag| source.matches(tag).count() != translated.matches(tag).count());
    if expected != actual || actual.windows(2).any(|pair| pair[0] == pair[1]) || changed_legacy_tags
    {
        return Err(
            "Preserve each source footnote ID exactly once; do not add, remove or renumber IDs"
                .into(),
        );
    }
    if actual.iter().any(|(inline, _)| *inline)
        && parse_inline_style_markup(translated, TextStyle::default()).is_none()
    {
        return Err("Malformed inline footnote structure".into());
    }
    Ok(())
}
