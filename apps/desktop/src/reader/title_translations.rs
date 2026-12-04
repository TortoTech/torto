//! TOC labels and their source headings share one accepted translation.
use super::*;
pub(super) use rebook_app_core::title_translations::{
    heading_text, linked_rows, ordinal_title, plain, preserve_ordinal,
};

impl DesktopReader {
    fn title_rows(&self, section: usize, block: usize) -> Vec<String> {
        self.semantic_layout
            .title_links
            .get(&(section, block))
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn reuse_title_translation(
        &self,
        section: usize,
        input: &TranslationBlockInput,
    ) -> Option<BlockTranslation> {
        if input.segment_index.is_some() {
            return None;
        }
        let rows = self.title_rows(section, input.block_index);
        let text = rows
            .iter()
            .find_map(|id| self.translation.canonical_titles.get(id))?;
        let text = if ordinal_title(&input.text).is_none() {
            ordinal_title(text)
                .map_or(text.as_str(), |(_, title)| title)
                .to_owned()
        } else {
            text.clone()
        };
        Some(BlockTranslation {
            block_index: input.block_index,
            segment_index: None,
            text,
        })
    }

    pub(super) fn canonicalize_title_translation(
        &mut self,
        section: usize,
        translation: &mut BlockTranslation,
    ) {
        if translation.segment_index.is_some() {
            return;
        }
        let rows = self.title_rows(section, translation.block_index);
        if rows.is_empty() {
            return;
        }
        if let Some(accepted) = rows
            .iter()
            .find_map(|id| self.translation.canonical_titles.get(id))
        {
            translation.text.clone_from(accepted);
        }
        let original = self
            .reader
            .toc_items()
            .into_iter()
            .find(|row| rows.contains(&row.id))
            .map(|row| row.label.clone())
            .unwrap_or_default();
        let canonical = preserve_ordinal(&original, &translation.text);
        let label = plain(&canonical);
        for id in rows {
            self.translation
                .canonical_titles
                .insert(id.clone(), canonical.clone());
            self.translation.toc_labels.insert(id, label.clone());
        }
        if let Some(original) = self
            .semantic_layout
            .originals
            .get(&section)
            .and_then(|section| section.blocks.get(translation.block_index))
            .and_then(heading_text)
            && ordinal_title(&original).is_none()
        {
            translation.text = ordinal_title(&canonical)
                .map_or(canonical.as_str(), |(_, title)| title)
                .to_owned();
        } else {
            translation.text = canonical;
        }
    }

    pub(super) fn accept_toc_titles(&mut self, ids: &[String], translations: &[BlockTranslation]) {
        for translation in translations {
            let Some(id) = ids.get(translation.block_index) else {
                continue;
            };
            if translation.text.trim().is_empty() {
                continue;
            }
            let original = self
                .reader
                .toc_items()
                .into_iter()
                .find(|row| row.id == *id)
                .map(|row| row.label.clone())
                .unwrap_or_default();
            let accepted = self
                .translation
                .canonical_titles
                .entry(id.clone())
                .or_insert_with(|| preserve_ordinal(&original, &translation.text));
            self.translation
                .toc_labels
                .insert(id.clone(), plain(accepted));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_heading_reuses_only_title_text_and_keeps_toc_ordinal_in_both_completion_orders() {
        for toc_first in [false, true] {
            let (mut reader, mut section, _) =
                super::super::semantic_layout::tests::fixture_with_toc(vec![
                    rebook_publication::TocEntry {
                        label: "CHAPTER 1 Accessible design".into(),
                        href: Some(PublicationUrl::parse("chapter.xhtml").unwrap()),
                        children: vec![],
                    },
                ]);
            let mut ordinal = section.blocks[0].clone();
            let Block::Text(text) = &mut ordinal else {
                panic!();
            };
            text.kind = TextBlockKind::Heading(2);
            let Inline::Text(run) = &mut text.content[0] else {
                panic!();
            };
            run.text = "CHAPTER 1".into();
            let mut title = ordinal.clone();
            let Block::Text(text) = &mut title else {
                panic!();
            };
            text.source.as_mut().unwrap().start.node = "title".into();
            text.source.as_mut().unwrap().end.node = "title".into();
            let Inline::Text(run) = &mut text.content[0] else {
                panic!();
            };
            run.text = "Accessible design".into();
            section.blocks = vec![ordinal, title];
            let row = reader.reader.toc_items()[0].clone();
            let mut separated = section.clone();
            separated.blocks.insert(
                1,
                Block::Separator(rebook_publication::SeparatorBlock {
                    text: None,
                    kind: rebook_publication::SeparatorKind::Rule,
                    in_quote: false,
                    image: None,
                    style: Default::default(),
                }),
            );
            assert!(linked_rows(&separated, 0, std::slice::from_ref(&row)).is_empty());
            assert_eq!(
                linked_rows(&separated, 2, std::slice::from_ref(&row)),
                vec![row.id.clone()]
            );
            assert!(linked_rows(&section, 0, std::slice::from_ref(&row)).is_empty());
            assert_eq!(
                linked_rows(&section, 1, std::slice::from_ref(&row)),
                vec![row.id.clone()]
            );
            reader
                .semantic_layout
                .originals
                .insert(0, Arc::new(section));
            reader
                .semantic_layout
                .title_links
                .insert((0, 1), vec![row.id.clone()]);
            let toc = BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "第一章 无障碍设计".into(),
            };
            if toc_first {
                reader.accept_toc_titles(std::slice::from_ref(&row.id), std::slice::from_ref(&toc));
            }
            let mut title = BlockTranslation {
                block_index: 1,
                segment_index: None,
                text: "无障碍设计".into(),
            };
            reader.canonicalize_title_translation(0, &mut title);
            reader.accept_toc_titles(std::slice::from_ref(&row.id), &[toc]);
            assert_eq!(title.text, "无障碍设计");
            assert!(ordinal_title(&reader.translation.toc_labels[&row.id]).is_some());
            let reused = reader
                .reuse_title_translation(
                    0,
                    &TranslationBlockInput {
                        block_index: 1,
                        segment_index: None,
                        text: "Accessible design".into(),
                    },
                )
                .unwrap();
            assert_eq!(reused.text, "无障碍设计");
        }
    }
    #[test]
    fn toc_target_links_to_its_heading_and_never_a_same_named_other_section() {
        let (mut reader, _, _) = super::super::semantic_layout::tests::fixture();
        let original = reader.semantic_source.original().parse_section(0).unwrap();
        let mut section = original.clone();
        let Block::Text(text) = &mut section.blocks[0] else {
            panic!()
        };
        text.kind = TextBlockKind::Heading(1);
        let row = rebook_reader::TocViewItem {
            id: "chapter".into(),
            label: "Heading".into(),
            target: Some(section.href.clone()),
            depth: 0,
            ancestors: vec![],
            has_children: false,
        };
        assert_eq!(
            linked_rows(&section, 0, std::slice::from_ref(&row)),
            vec!["chapter"]
        );
        reader
            .semantic_layout
            .originals
            .insert(0, Arc::new(section));
        reader.accept_toc_titles(
            &["chapter".into()],
            &[BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "统一标题".into(),
            }],
        );
        reader.accept_toc_titles(
            &["chapter".into()],
            &[BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "另一个翻译".into(),
            }],
        );
        assert_eq!(reader.translation.toc_labels["chapter"], "统一标题");
    }

    #[test]
    fn heading_and_toc_share_the_first_accepted_translation_in_both_completion_orders() {
        for toc_first in [false, true] {
            let (mut reader, mut section, _) =
                super::super::semantic_layout::tests::fixture_with_toc(vec![
                    rebook_publication::TocEntry {
                        label: "Heading".into(),
                        href: Some(PublicationUrl::parse("chapter.xhtml").unwrap()),
                        children: vec![],
                    },
                ]);
            let Block::Text(t) = &mut section.blocks[0] else {
                panic!()
            };
            t.kind = TextBlockKind::Heading(1);
            reader
                .semantic_layout
                .originals
                .insert(0, Arc::new(section));
            let id = reader.reader.toc_items()[0].id.clone();
            reader
                .semantic_layout
                .title_links
                .insert((0, 0), vec![id.clone()]);
            let toc = BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "目录译文".into(),
            };
            let mut heading = BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "<strong>标题译文</strong>".into(),
            };
            if toc_first {
                reader.accept_toc_titles(std::slice::from_ref(&id), std::slice::from_ref(&toc));
            }
            reader.canonicalize_title_translation(0, &mut heading);
            reader.accept_toc_titles(std::slice::from_ref(&id), std::slice::from_ref(&toc));
            let expected = if toc_first {
                "目录译文"
            } else {
                "标题译文"
            };
            assert_eq!(reader.translation.toc_labels[&id], expected);
            assert_eq!(plain(&heading.text), expected);
            let reused = reader
                .reuse_title_translation(
                    0,
                    &TranslationBlockInput {
                        block_index: 0,
                        segment_index: None,
                        text: "Heading".into(),
                    },
                )
                .unwrap();
            assert_eq!(reused.text, heading.text);
        }
    }
}
