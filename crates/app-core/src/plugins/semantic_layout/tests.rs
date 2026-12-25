use super::*;
fn wire_text(message: &Value) -> String {
    message["content"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            message["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect()
        })
}
use crate::plugins::{BlockTranslation, TranslationBookSource, TranslationMode};
use rebook_publication::{
    ImageBlock, ImageText, Metadata, PublicationId, SourceAnchor, SpineItem, SpineItemId, TextRun,
};

pub(super) fn text(id: &str, content: &str) -> Block {
    let start = SourceAnchor {
        spine: SpineItemId::new("chapter").unwrap(),
        node: id.into(),
        text_offset: 0,
    };
    let end = SourceAnchor {
        text_offset: content.chars().count() as u64,
        ..start.clone()
    };
    Block::Text(TextBlock {
        kind: TextBlockKind::Paragraph,
        content: vec![Inline::Text(TextRun {
            text: content.into(),
            style: rebook_publication::TextStyle::default(),
            link: None,
        })],
        style: rebook_publication::BlockStyle::default(),
        source: Some(SourceRange { start, end }),
    })
}

pub(super) fn image(id: &str) -> Block {
    Block::Image(ImageBlock {
        decoration: None,
        ocr_text: None,
        formula_image: false,
        formula: None,
        href: PublicationUrl::parse("image.png").unwrap(),
        alt: String::new(),
        style: rebook_publication::ImageStyle::default(),
        source: source(&text(id, "image")).cloned(),
        text_layer: None,
    })
}

pub(super) fn section(blocks: Vec<Block>) -> Section {
    Section {
        id: SpineItemId::new("chapter").unwrap(),
        href: PublicationUrl::parse("chapter.xhtml").unwrap(),
        blocks,
        anchors: vec![],
    }
}

fn validate(groups: &[Proposal], section: &Section) -> Result<(), String> {
    validate_window(
        groups,
        section,
        &RecognitionRoles::default(),
        0..section.blocks.len(),
        0..section.blocks.len(),
    )
}

#[test]
fn restores_formula_notes_cached_under_the_old_mathml_fingerprint() {
    use rebook_publication::{MathRun, MathSource};
    let mut native = section(vec![text("math", "")]);
    let Block::Text(block) = &mut native.blocks[0] else { panic!() };
    let anchor = block.source.clone().unwrap();
    let latex = r"\frac{a}{b}";
    let math = MathSource::PresentationMathMl {
        mathml: "<math><mfrac><mi>a</mi><mi>b</mi></mfrac></math>".into(),
        tex_annotation: None,
        fallback: Some("a b".into()),
    };
    block.content = vec![Inline::Math(MathRun {
        source: math.clone(), display: true, original: None, size_scale: 1.0,
    })];

    let hash = fingerprint(&native);
    let legacy = legacy_mathml_fingerprint(&native).unwrap();
    assert_ne!(hash, legacy);
    let identity = json!(["mathml-note-migration", uuid::Uuid::new_v4().to_string()]);
    let path = recognition_path(&identity, &legacy).unwrap();
    crate::persistence::write_json_atomic(
        &path,
        &json!({
            "fingerprint":legacy, "formulas_checked":true,
            "annotations":[{"FormulaNotes":{
                "source":anchor, "latex":latex, "language":"English",
                "notes":[{"symbol":"a","meaning":"Numerator","unit":"","known":true,"evidence":"Numerator"}]
            }}]
        }),
    ).unwrap();
    let restored = load_recognition_with_hash(&native, &identity, &hash).unwrap();
    assert_eq!(restored.fingerprint, hash);
    assert_eq!(restored.annotations.len(), 1);
    let source = original_source(native);
    let overlay = SemanticLayoutSource::new(source.clone(), source);
    assert!(overlay.install(0, restored));
    assert_eq!(overlay.formula_source_notes(&anchor, &math)[0].meaning, "Numerator");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn old_image_policy_keeps_semantic_groups_and_accepts_current_partial_images() {
    let mut raw = section(vec![
        text("a", "First borrowed line"),
        text("b", "Second borrowed line"),
        image("glyph"),
    ]);
    for block in &mut raw.blocks[..2] {
        if let Block::Text(text) = block {
            text.style.paragraph_group = Some(17);
        }
    }
    let original = original_source(raw.clone());
    let overlay = SemanticLayoutSource::new(original.clone(), original);
    let group = annotation(
        &Proposal::Quote {
            body: vec![0, 1],
            attribution: None,
            alignment: None,
        },
        &raw,
    );
    let Block::Image(image) = &raw.blocks[2] else {
        panic!()
    };
    let replacement = Annotation::ImageText {
        href: image.href.clone(),
        text: ImageText {
            text: "legacy transcription".into(),
            literal: true,
            translated: None,
        },
    };
    let identity = json!(["old-image-policy-test", uuid::Uuid::new_v4().to_string()]);
    let path = recognition_path(&identity, &fingerprint(&raw)).unwrap();
    crate::persistence::write_json_atomic(
        &path,
        &Recognition {
            formulas_checked: true,
            image_text_revision: 2,
            fingerprint: fingerprint(&raw),
            skipped_groups: 0,
            annotations: vec![group, replacement],
        },
    )
    .unwrap();
    *overlay.cache_identity.write().unwrap() = Some(identity.clone());
    assert!(
        load_recognition(&raw, &identity).is_none(),
        "old image decisions cannot satisfy new requests"
    );
    assert!(
        load_recognition_inner(&raw, &identity, &fingerprint(&raw), false).is_some(),
        "semantic groups remain a valid cache hit"
    );
    let displayed = overlay.parse_section(0).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(overlay.has_recognition(0, &fingerprint(&raw)));
    assert!(!overlay.has_current_recognition(0, &fingerprint(&raw)));
    assert!(matches!(&displayed.blocks[0], Block::Quote(q) if q.body.len()==2));
    assert_eq!(
        displayed.blocks[1], raw.blocks[2],
        "outdated text must remain the authored image"
    );
    let scoped = scope_section(&raw, 2..3);
    assert!(overlay.install_scope(
        0,
        &fingerprint(&raw),
        2..3,
        Recognition {
            formulas_checked: true,
            image_text_revision: formulas::TEXT_REVISION,
            fingerprint: fingerprint(&scoped),
            skipped_groups: 0,
            annotations: vec![Annotation::ImageText {
                href: image.href.clone(),
                text: ImageText {
                    text: "か".into(),
                    literal: true,
                    translated: None,
                }
            }],
        }
    ));
    let current = overlay.parse_section(0).unwrap();
    assert_eq!(
        current.blocks[0], displayed.blocks[0],
        "image recheck must preserve the existing quote"
    );
    assert!(
        matches!(&current.blocks[1], Block::Text(t) if matches!(&t.content[0], Inline::Image(r) if r.image.ocr_text.as_ref().unwrap().text=="か"))
    );
}

#[test]
fn authored_container_is_sent_whole_and_can_become_an_unattributed_quote() {
    let mut s = section(vec![
        text("intro", "The following is an excerpt:"),
        text("a", "First borrowed line"),
        text("b", "Second borrowed line"),
        text("after", "Narration resumes."),
    ]);
    for b in &mut s.blocks[1..3] {
        if let Block::Text(t) = b {
            t.style.paragraph_group = Some(17);
        }
    }
    let input = unified_window_input(&s, &RecognitionRoles::default(), 1..3, 0..4, &[]);
    assert_eq!(input["paragraph_groups"], json!([[1, 2]]));
    assert_eq!(wire::decode(&wire::encode(&input)), input);
    let group = Proposal::Quote {
        body: vec![1, 2],
        attribution: None,
        alignment: Some(QuoteAlignment::Start),
    };
    assert!(validate(&[group.clone()], &s).is_ok());
    assert!(
        validate(
            &[Proposal::Quote {
                body: vec![1],
                attribution: None,
                alignment: None
            }],
            &s
        )
        .is_err()
    );
    assert!(
        validate(
            &[Proposal::Quote {
                body: vec![0, 1, 2],
                attribution: None,
                alignment: None
            }],
            &s
        )
        .is_err()
    );
    if let Block::Text(t) = &mut s.blocks[1] {
        t.style.authored_alignment = Some(rebook_publication::TextAlignment::Center);
    }
    if let Block::Text(t) = &mut s.blocks[2] {
        t.style.authored_alignment = Some(rebook_publication::TextAlignment::End);
    }
    let old_sources: Vec<_> = s.blocks[1..3].iter().map(|b| source(b).cloned()).collect();
    let a = annotation(&group, &s);
    compose(&mut s.blocks, &a);
    let Block::Quote(q) = &s.blocks[1] else {
        panic!("group becomes a quote")
    };
    assert_eq!(q.body.len(), 2);
    assert!(q.attribution.is_none());
    assert_eq!(
        q.body.iter().map(|t| t.source.clone()).collect::<Vec<_>>(),
        old_sources
    );
    assert_eq!(
        q.body[0].style.authored_alignment,
        Some(rebook_publication::TextAlignment::Center)
    );
    assert_eq!(
        q.body[1].style.authored_alignment,
        Some(rebook_publication::TextAlignment::End)
    );
    assert_eq!(q.body[0].style.paragraph_group, Some(17));
    assert_eq!(s.blocks.len(), 3);
    let schema = completion_options(&RecognitionRoles::default());
    assert!(
        jsonschema::validator_for(&schema["output_schema"])
            .unwrap()
            .is_valid(&json!({"groups":[group],"citations":[],"formulas":[]}))
    );
}

#[test]
fn protected_semantics_are_not_classification_targets() {
    let mut quote = text("q", "Previously recognized quotation");
    if let Block::Text(text) = &mut quote {
        text.kind = TextBlockKind::Blockquote;
    }
    assert_eq!(
        input_block(0, &quote),
        json!({"id":0,"type":"protected_boundary"})
    );
    let section = section(vec![quote]);
    assert!(
        validate(
            &[Proposal::Quote {
                alignment: None,
                body: vec![0],
                attribution: None
            }],
            &section
        )
        .is_err()
    );
    let figure = Block::Figure(FigureBlock {
        body: Vec::new(),
        images: vec![],
        captions: vec![],
        caption_position: CaptionPosition::default(),
        style: rebook_publication::BlockStyle::default(),
        source: None,
    });
    assert_eq!(input_block(1, &figure)["type"], "protected_boundary");
}

#[test]
fn recognized_standalone_caption_protects_its_adjacent_images_and_cached_proposals() {
    for before in [false, true] {
        let mut caption = text("caption", "Figure 4.3. Existing caption");
        if let Block::Text(text) = &mut caption {
            text.kind = TextBlockKind::Caption;
        }
        let blocks = if before {
            vec![
                caption,
                image("one"),
                image("two"),
                text("body", "Narrative"),
            ]
        } else {
            vec![
                text("body", "Narrative mentioning the figure"),
                image("one"),
                image("two"),
                caption,
            ]
        };
        let section = section(blocks);
        assert_eq!(
            section_input_block(&section, 1)["type"],
            "protected_boundary"
        );
        assert_eq!(
            section_input_block(&section, 2)["type"],
            "protected_boundary"
        );
        assert!(
            validate(
                &[Proposal::Figure {
                    images: vec![1, 2],
                    captions: vec![if before { 3 } else { 0 }]
                }],
                &section
            )
            .is_err()
        );
    }
}

#[test]
fn one_invalid_caption_does_not_discard_a_valid_quote_or_relax_validation() {
    let section = section(vec![
        text("q", "Epigraph"),
        text("a", "Author"),
        image("i"),
        text("p", "Ordinary prose"),
        text("c", "Caption"),
    ]);
    let proposals = vec![
        Proposal::Quote {
            alignment: None,
            body: vec![0],
            attribution: Some(1),
        },
        Proposal::Figure {
            images: vec![2],
            captions: vec![4],
        },
        Proposal::Quote {
            alignment: None,
            body: vec![0],
            attribution: Some(1),
        },
    ];
    let safe = retain_valid_groups(
        &proposals,
        &section,
        &RecognitionRoles::default(),
        0..5,
        0..5,
    );
    assert_eq!(safe.groups.len(), 1);
    assert_eq!(safe.skipped_groups, 2);
    validate(&safe.groups, &section).unwrap();
}

#[test]
fn rejects_hallucinated_overlapping_discontinuous_and_reversed_groups() {
    let section = section(vec![
        text("a", "First"),
        text("b", "Second"),
        text("c", "Credit"),
    ]);
    for body in [vec![], vec![99], vec![0, 2], vec![1, 0], vec![0, 0]] {
        assert!(
            validate(
                &[Proposal::Quote {
                    body,
                    attribution: None,
                    alignment: None,
                }],
                &section
            )
            .is_err()
        );
    }
    assert!(
        validate(
            &[
                Proposal::Quote {
                    alignment: None,
                    body: vec![0, 1],
                    attribution: Some(2)
                },
                Proposal::Quote {
                    alignment: None,
                    body: vec![1],
                    attribution: None
                }
            ],
            &section
        )
        .is_err()
    );
    assert!(
        validate(
            &[Proposal::Quote {
                alignment: None,
                body: vec![1],
                attribution: Some(0)
            }],
            &section
        )
        .is_err()
    );
}

#[test]
fn captions_require_adjacent_images_and_respect_disabled_types() {
    let section = section(vec![
        image("i"),
        text("c", "Figure 1. A diagram."),
        text("p", "Narrative"),
    ]);
    let good = Proposal::Figure {
        images: vec![0],
        captions: vec![1],
    };
    assert!(validate(std::slice::from_ref(&good), &section).is_ok());
    assert!(
        validate(
            &[Proposal::Figure {
                images: vec![0],
                captions: vec![2]
            }],
            &section
        )
        .is_err()
    );
    assert!(
        validate_window(
            &[good],
            &section,
            &RecognitionRoles {
                captions: false,
                ..Default::default()
            },
            0..3,
            0..3
        )
        .is_err()
    );
}

#[test]
fn quote_composition_preserves_sources_and_bilingual_attribution() {
    let mut original = section(vec![
        text("a", "Quotation"),
        text("b", "Second paragraph"),
        text("c", "Author"),
        text("p", "Narrative"),
    ]);
    for block in &mut original.blocks {
        if let Block::Text(text) = block {
            for inline in &mut text.content {
                if let Inline::Text(run) = inline {
                    run.style.keyword_size_scale = Some(0.75);
                }
            }
        }
    }
    let group = Proposal::Quote {
        alignment: None,
        body: vec![0, 1],
        attribution: Some(2),
    };
    let annotation = annotation(&group, &original);
    let mut blocks = Vec::new();
    for block in &original.blocks {
        blocks.push(block.clone());
        if let Block::Text(mut translated) = block.clone() {
            translated.source = None;
            translated.content = vec![Inline::Text(TextRun {
                text: "翻译".into(),
                style: rebook_publication::TextStyle {
                    keyword_size_scale: Some(0.75),
                    ..Default::default()
                },
                link: None,
            })];
            blocks.push(Block::Text(translated));
        }
    }
    compose(&mut blocks, &annotation);
    let Block::Quote(quote) = &blocks[0] else {
        panic!("quote missing");
    };
    assert_eq!(quote.body.len(), 4);
    assert_eq!(quote.body[0].source.as_ref(), source(&original.blocks[0]));
    let credit = quote.attribution.as_ref().unwrap();
    assert!(
        quote
            .body
            .iter()
            .chain(std::iter::once(credit))
            .all(|text| text.content.iter().all(|inline| match inline {
                Inline::Text(run) => run.style.keyword_size_scale == Some(0.75),
                _ => true,
            }))
    );
    assert_eq!(credit.source.as_ref(), source(&original.blocks[2]));
    assert!(text_block_text(credit).contains("翻译"));
    assert_eq!(blocks.len(), 3); // untouched narrative and companion
}

#[test]
fn figure_composition_preserves_order_and_all_images() {
    for before in [true, false] {
        let blocks = if before {
            vec![text("c", "Caption"), image("a"), image("b")]
        } else {
            vec![image("a"), image("b"), text("c", "Caption")]
        };
        let original = section(blocks);
        let group = if before {
            Proposal::Figure {
                images: vec![1, 2],
                captions: vec![0],
            }
        } else {
            Proposal::Figure {
                images: vec![0, 1],
                captions: vec![2],
            }
        };
        validate(std::slice::from_ref(&group), &original).unwrap();
        let mut blocks = original.blocks.clone();
        compose(&mut blocks, &annotation(&group, &original));
        let Block::Figure(figure) = &blocks[0] else {
            panic!("figure missing");
        };
        assert_eq!(figure.images.len(), 2);
        assert_eq!(figure.captions[0].kind, TextBlockKind::Caption);
        assert_eq!(
            figure.caption_position,
            if before {
                CaptionPosition::Before
            } else {
                CaptionPosition::After
            }
        );
    }
}

struct TestSource {
    book: Book,
    section: Section,
    picture: Option<Arc<[u8]>>,
}
impl BookSource for TestSource {
    fn book(&self) -> &Book {
        &self.book
    }
    fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
        Ok(self.section.clone())
    }
    fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
        self.picture.as_ref().map(|bytes| Resource {
            href: href.clone(), media_type: "image/png".into(), bytes: bytes.clone()
        }).ok_or_else(|| PublicationError::ResourceNotFound(href.to_string()))
    }
}

pub(super) fn original_source(section: Section) -> Arc<dyn BookSource> {
    Arc::new(test_source(section))
}

pub(super) fn picture_source(section: Section) -> Arc<dyn BookSource> {
    let mut source = test_source(section);
    let mut bytes = std::io::Cursor::new(Vec::new());
    let red_square = image::RgbImage::from_pixel(42, 42, image::Rgb([212, 24, 20]));
    red_square.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    source.picture = Some(bytes.into_inner().into());
    Arc::new(source)
}

fn test_source(section: Section) -> TestSource {
    TestSource {
        book: Book {
            id: PublicationId::new("semantic-test").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: vec![SpineItem {
                id: section.id.clone(),
                href: section.href.clone(),
                media_type: "application/xhtml+xml".into(),
                linear: true,
                properties: vec![],
            }],
            table_of_contents: vec![],
        },
        section,
        picture: None,
    }
}

#[test]
fn recognition_tasks_fit_the_windows_ui_thread_stack() {
    let section = section(vec![text("a", "A paragraph to recognize.")]);
    let source = original_source(section.clone());
    let settings = PluginSettings::default();
    // These entry points are embedded in scheduler and task-local futures before
    // Tokio receives them. Their provider state must not grow every caller's stack.
    let visible = recognize_visible(&section, 0..1, "stack-test", &settings, source.as_ref());
    let whole = recognize_with_source(&section, "stack-test", &settings, source.as_ref());
    for bytes in [std::mem::size_of_val(&visible), std::mem::size_of_val(&whole)] {
        assert!(
            bytes < 16 * 1024,
            "recognition future retains {bytes} bytes inline"
        );
    }
    drop((visible, whole));
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let task = runtime.spawn(log::with_job("stack-test".into(), async move {
                recognize_visible(&section, 0..1, "stack-test", &settings, source.as_ref()).await
            }));
            // No provider is configured: exercise task creation and polling without
            // contacting a model or sending book content over the network.
            assert!(runtime.block_on(task).unwrap().is_err());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn visible_recognition_future_fits_native_ui_task_stacks() {
    let section = section(vec![image("cover")]);
    let source = original_source(section.clone());
    let settings = PluginSettings::default();
    let future = recognize_visible(&section, 0..1, "cover-book", &settings, source.as_ref());
    let bytes = std::mem::size_of_val(&future);
    // The desktop scheduler and task-local context also wrap this future.
    // A large request future must not multiply through those layers onto the
    // native event callback stack before any asynchronous work can start.
    assert!(bytes <= 64 * 1024, "visible recognition future occupies {bytes} bytes");
}

#[test]
fn translation_indices_survive_semantic_toggle_and_changed_content_is_rejected() {
    let section = section(vec![
        text("a", "Quotation"),
        text("c", "Credit"),
        text("n", "Narrative"),
    ]);
    let original = original_source(section.clone());
    let translations = Arc::new(TranslationBookSource::new(
        original.clone(),
        TranslationMode::Bilingual,
    ));
    translations.set_enabled(true).unwrap();
    translations
        .store_batch(
            0,
            &[BlockTranslation {
                block_index: 0,
                segment_index: None,
                text: "引用翻译".into(),
            }],
        )
        .unwrap();
    let overlay = SemanticLayoutSource::new(translations.clone(), original);
    let recognition = Recognition {
        formulas_checked: true,
        image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
        fingerprint: fingerprint(&section),
        skipped_groups: 0,
        annotations: vec![annotation(
            &Proposal::Quote {
                alignment: None,
                body: vec![0],
                attribution: Some(1),
            },
            &section,
        )],
    };
    assert!(overlay.install(0, recognition.clone()));
    let composed = overlay.parse_section(0).unwrap();
    assert!(matches!(&composed.blocks[0],Block::Quote(q) if q.body.len()==2));
    overlay.clear();
    assert_eq!(
        overlay.parse_section(0).unwrap(),
        translations.parse_section(0).unwrap()
    );
    assert!(!overlay.install(
        0,
        Recognition {
            formulas_checked: true,
            image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
            fingerprint: "stale".into(),
            ..recognition
        }
    ));
}

#[test]
fn scoped_layout_and_translation_commute_without_completing_the_whole_chapter() {
    for mode in [TranslationMode::Replace, TranslationMode::Bilingual] {
        let mut results = Vec::new();
        for translate_first in [false, true] {
            let section = section(vec![
                text("a", "Quotation"),
                text("c", "Credit"),
                text("n", "Narrative"),
            ]);
            let original = original_source(section.clone());
            let translations = Arc::new(TranslationBookSource::new(original.clone(), mode));
            translations.set_enabled(true).unwrap();
            let overlay = SemanticLayoutSource::new(translations.clone(), original);
            let translate = || {
                translations
                    .store_batch(
                        0,
                        &[BlockTranslation {
                            block_index: 0,
                            segment_index: None,
                            text: "Translated quotation".into(),
                        }],
                    )
                    .unwrap()
            };
            if translate_first {
                translate();
            }
            let scoped = scope_section(&section, 0..2);
            let result = Recognition {
                formulas_checked: true,
                image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
                fingerprint: fingerprint(&scoped),
                skipped_groups: 0,
                annotations: vec![annotation(
                    &Proposal::Quote {
                        alignment: None,
                        body: vec![0],
                        attribution: Some(1),
                    },
                    &scoped,
                )],
            };
            assert!(!overlay.install_scope(0, "stale", 0..2, result.clone()));
            assert!(overlay.install_scope(0, &fingerprint(&section), 0..2, result));
            assert!(!overlay.has_recognition(0, &fingerprint(&section)));
            if !translate_first {
                translate();
            }
            let composed = overlay.parse_section(0).unwrap();
            assert!(
                matches!(&composed.blocks[0], Block::Quote(q) if q.body.len() == if mode == TranslationMode::Bilingual { 2 } else { 1 })
            );
            assert_eq!(composed.blocks.last(), section.blocks.last());
            let remainder = scope_section(&section, 2..3);
            overlay.install_scope(
                0,
                &fingerprint(&section),
                2..3,
                Recognition {
                    formulas_checked: true,
                    image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
                    fingerprint: fingerprint(&remainder),
                    skipped_groups: 0,
                    annotations: vec![],
                },
            );
            assert_eq!(overlay.parse_section(0).unwrap(), composed);
            // A previously cached whole chapter must not mask fresh subsection
            // results after its original text has changed.
            overlay.state.write().unwrap().insert(
                0,
                Recognition {
                    formulas_checked: true,
                    image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
                    fingerprint: "old-content".into(),
                    skipped_groups: 0,
                    annotations: vec![],
                },
            );
            assert_eq!(overlay.parse_section(0).unwrap(), composed);
            results.push(composed);
            overlay.clear();
            assert_eq!(
                overlay.parse_section(0).unwrap(),
                translations.parse_section(0).unwrap()
            );
        }
        assert_eq!(results[0], results[1]);
    }
}

#[test]
fn visible_targets_accept_related_credit_but_ignore_context_only_changes() {
    let original = section(vec![
        text("credit", "Mira Vale wrote:"),
        text("quote", "Words to remember."),
        text("other", "Unrelated context."),
    ]);
    let proposal = Proposal::QuoteBefore {
        body: vec![1],
        attribution: 0,
        alignment: None,
    };
    validate_window(
        std::slice::from_ref(&proposal),
        &original,
        &RecognitionRoles::default(),
        1..2,
        0..3,
    )
    .unwrap();
    assert!(
        validate_window(
            std::slice::from_ref(&proposal),
            &original,
            &RecognitionRoles::default(),
            2..3,
            0..3
        )
        .is_err()
    );
    let mut result = empty_recognition(&original);
    result.annotations = vec![
        annotation(&proposal, &original),
        Annotation::SectionHeading {
            source: source(&original.blocks[2]).unwrap().clone(),
        },
    ];
    let groups = recognition_groups(&original, 1..2, result);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].0, 0..2);
    assert_eq!(groups[0].1.annotations.len(), 1);
}

#[test]
fn independent_visible_paragraphs_get_independent_commit_groups() {
    let original = section(vec![
        text("a", "First"),
        text("b", "Second"),
        text("c", "Offscreen"),
    ]);
    let groups = recognition_groups(&original, 0..2, empty_recognition(&original));
    assert_eq!(
        groups
            .iter()
            .map(|group| group.0.clone())
            .collect::<Vec<_>>(),
        vec![0..1, 1..2]
    );
}

#[test]
fn visible_request_sends_context_without_targeting_the_next_paragraph() {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = std::io::BufReader::new(&mut socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        let compact: Value = serde_json::from_str(&wire_text(&request["messages"][1])).unwrap();
        assert!(compact.get("bs").is_some());
        assert!(compact.get("blocks").is_none());
        let input = wire::decode(&compact);
        assert_eq!(input["target_start"], 1);
        assert_eq!(input["target_end_exclusive"], 2);
        assert_eq!(input["blocks"].as_array().unwrap().len(), 3);
        let body =
            json!({"choices":[{"index":0,"finish_reason":"stop","message":{"content":"{\"g\":[],\"c\":[],\"f\":[]}"}}]}).to_string();
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    let original = section(vec![
        text("a", "Before context."),
        text("b", "Visible paragraph."),
        text("c", "After context."),
    ]);
    let mut settings = PluginSettings::default().with_test_model();
    settings.providers[0].kind = crate::plugins::AiProviderKind::OpenAi;
    settings.semantic_layout.enabled = true;
    settings.semantic_layout.provider = settings.providers[0].id.clone();
    settings.semantic_layout.model = settings.providers[0].models[0].id.clone();
    settings.providers[0].api_key = "fixture".into();
    settings.providers[0].base_url = format!("http://{address}/v1");
    let source = original_source(original.clone());
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(recognize_visible(
            &original,
            1..2,
            "visible-only-test",
            &settings,
            source.as_ref(),
        ))
        .unwrap();
    assert!(result.annotations.is_empty());
    server.join().unwrap();
}

#[test]
fn settings_migrate_disabled_and_missing_selection_is_not_replaced() {
    let mut settings: PluginSettings = serde_json::from_value(json!({})).unwrap();
    assert!(!settings.semantic_layout.enabled);
    settings.semantic_layout.provider = "deleted".into();
    settings.semantic_layout.model = "missing".into();
    settings.normalize();
    assert_eq!(settings.semantic_layout.provider, "deleted");
    assert!(settings.semantic_layout_endpoint().is_err());
    let roundtrip: PluginSettings =
        serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
    assert_eq!(roundtrip.semantic_layout, settings.semantic_layout);
    let legacy: SemanticLayoutSettings =
        serde_json::from_value(json!({"enabled":true,"quotes":false,"captions":false})).unwrap();
    assert!(legacy.enabled);
    let serialized = serde_json::to_value(legacy).unwrap();
    assert!(serialized.get("quotes").is_none() && serialized.get("captions").is_none());
}

#[test]
#[ignore = "requires TORTO_SEMANTIC_BOOK; diagnoses a full chapter using the current configured model"]
fn live_semantic_layout_full_chapter() {
    let path = std::env::var("TORTO_SEMANTIC_BOOK").expect("set book path");
    let index: usize = std::env::var("TORTO_SEMANTIC_SECTION")
        .unwrap_or_else(|_| "6".into())
        .parse()
        .unwrap();
    let opened = rebook_formats::open_file(path).unwrap();
    let source = opened.source();
    let section = source.parse_section(index).unwrap();
    let settings = PluginSettings::load_default().unwrap();
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(recognize_with_source(
            &section,
            source.book().id.as_str(),
            &settings,
            source.as_ref(),
        ));
    println!(
        "section {index}, {} blocks: {}",
        section.blocks.len(),
        result
            .as_ref()
            .map_or_else(|e| e.clone(), |r| format!("{} groups", r.annotations.len()))
    );
    assert!(
        result.is_ok(),
        "inspect semantic-layout.log for window and failure details"
    );
}

#[test]
#[ignore = "requires TORTO_SEMANTIC_BOOK pointing to local The Hand; no network requests"]
fn local_hand_reflow_geometry() {
    use rebook_layout::{
        LayoutEngine, LayoutViewport, PageItem, ReaderStyle, ReaderTypesetting, SpreadMode,
    };
    let opened = rebook_formats::open_file(std::env::var("TORTO_SEMANTIC_BOOK").unwrap()).unwrap();
    let source = opened.source();
    let index = source
        .book()
        .sections
        .iter()
        .position(|s| s.href.path().contains("_c04_"))
        .unwrap();
    let original = source.parse_section(index).unwrap();
    let target = original
        .blocks
        .iter()
        .position(|b| {
            paragraph(b)
                .is_some_and(|t| text_block_text(t).starts_with("The obligatory lengthening"))
        })
        .unwrap();
    println!("target paragraph={target}, image={}", target + 1);
    assert!(
        !image_needs_caption(&original, target + 1),
        "existing Figure 4.3 caption must protect the image"
    );
    let mut augmented = original.clone();
    assert!(matches!(original.blocks[target + 1], Block::Image(_)));
    compose(
        &mut augmented.blocks,
        &annotation(
            &Proposal::Figure {
                images: vec![target + 1],
                captions: vec![target],
            },
            &original,
        ),
    );
    let mut engine =
        LayoutEngine::with_fonts(crate::fonts::embedded_reader_fonts().iter().cloned());
    let mut style = ReaderStyle {
        typesetting: ReaderTypesetting::unified(),
        spread: SpreadMode::Scroll,
        writing_system: source.book().metadata.writing_system(),
        horizontal_margin: 40.0,
        top_margin: 0.0,
        bottom_margin: 0.0,
        ..ReaderStyle::default()
    };
    style.typography = rebook_layout::ReaderTypography::default();
    for width in [800, 880, 1000] {
        for (name, section) in [
            ("original", &original),
            ("augmented", &augmented),
            ("restored", &original),
        ] {
            let layout = engine
                .layout_section(
                    source.as_ref(),
                    section,
                    LayoutViewport::new(width, 700).unwrap(),
                    &style,
                )
                .unwrap();
            for (page_index, page) in layout.pages.iter().enumerate() {
                let display = rebook_renderer::DisplayListCompiler.compile(page);
                for (item_index, item) in page.items.iter().enumerate() {
                    if let PageItem::Image(image) = item {
                        let prior = page.items[..item_index]
                            .iter()
                            .filter_map(|item| match item {
                                PageItem::Text(text) if text.source.is_some() => Some(text),
                                _ => None,
                            })
                            .last();
                        if let Some(text) = prior {
                            let rects = display
                                .source_rects(std::slice::from_ref(text.source.as_ref().unwrap()));
                            let bottom =
                                rects.iter().map(|r| r.y1).fold(f64::NEG_INFINITY, f64::max);
                            assert!(
                                bottom <= f64::from(image.y) + 0.1,
                                "{name} width={width} page={page_index} text bottom={bottom} image y={}",
                                image.y
                            );
                        }
                    }
                }
            }
            println!("{width} {name}: {} pages checked", layout.pages.len());
        }
    }
}

#[test]
fn cached_negative_results_load_without_a_request_and_content_changes_miss() {
    let section = section(vec![text("a", "Ordinary narrative")]);
    let identity = json!(["test", uuid::Uuid::new_v4().to_string()]);
    let hash = fingerprint(&section);
    let path = recognition_path(&identity, &hash).unwrap();
    let result = Recognition {
        formulas_checked: true,
        image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
        fingerprint: hash.clone(),
        skipped_groups: 0,
        annotations: vec![],
    };
    crate::persistence::write_json_atomic(&path, &result).unwrap();
    let original = original_source(section.clone());
    let overlay = SemanticLayoutSource::new(original.clone(), original);
    *overlay.cache_identity.write().unwrap() = Some(identity.clone());
    assert_eq!(overlay.parse_section(0).unwrap(), section);
    assert!(overlay.has_recognition(0, &hash));
    let mut edited = section.clone();
    edited.blocks.push(text("b", "New content"));
    assert!(load_recognition(&edited, &identity).is_none());
    assert!(load_recognition(&section, &json!(["different-model"])).is_none());
    std::fs::write(&path, b"invalid json").unwrap();
    assert!(load_recognition(&section, &identity).is_none());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn missing_recognition_cache_notices_a_new_file_and_configuration_reset() {
    let section = section(vec![text("a", "Ordinary narrative")]);
    let identity = json!(["missing-test", uuid::Uuid::new_v4().to_string()]);
    let hash = fingerprint(&section);
    let path = recognition_path(&identity, &hash).unwrap();
    let original = Arc::new(crate::plugins::RewriteBookSource::new(original_source(
        section.clone(),
    )));
    let overlay = SemanticLayoutSource::new(original.clone(), original);
    *overlay.cache_identity.write().unwrap() = Some(identity.clone());
    for _ in 0..2 {
        assert_eq!(overlay.parse_section(0).unwrap(), section);
    }
    assert!(overlay.recognition_misses.read().unwrap().contains_key(&0));
    crate::persistence::write_json_atomic(
        &path,
        &Recognition {
            formulas_checked: true,
            image_text_revision: crate::plugins::semantic_layout::formulas::TEXT_REVISION,
            fingerprint: hash.clone(),
            skipped_groups: 0,
            annotations: vec![],
        },
    )
    .unwrap();
    assert_eq!(overlay.parse_section(0).unwrap(), section);
    assert!(overlay.has_recognition(0, &hash));
    assert!(overlay.recognition_misses.read().unwrap().is_empty());
    overlay.configure("different-configuration", &PluginSettings::default());
    assert!(!overlay.has_recognition(0, &hash));
    assert!(overlay.recognition_misses.read().unwrap().is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cached_fingerprint_tracks_rewrite_and_rollback_generations() {
    let section = section(vec![text("a", "Claim (Smith, 2020).")]);
    let original = Arc::new(crate::plugins::RewriteBookSource::new(original_source(
        section.clone(),
    )));
    let overlay = SemanticLayoutSource::new(original.clone(), original.clone());
    let (_, initial_hash) = overlay.original_snapshot(0).unwrap();
    assert_eq!(overlay.original_snapshot(0).unwrap().1, initial_hash);
    assert_eq!(
        overlay.fingerprints.read().unwrap()[&0].0,
        original.revision()
    );
    let transaction = original
        .apply_rewrites(&[crate::plugins::rewrite::BlockRewrite {
            section_index: 0,
            block_id: "a".into(),
            text: "Claim (Jones, 2021).".into(),
        }])
        .unwrap();
    assert_ne!(overlay.original_snapshot(0).unwrap().1, initial_hash);
    original.rollback(transaction).unwrap();
    assert_eq!(overlay.original_snapshot(0).unwrap().1, initial_hash);
    original.clear_parsed_cache();
    assert_eq!(overlay.original_snapshot(0).unwrap().1, initial_hash);
    assert_eq!(
        overlay.fingerprints.read().unwrap()[&0].0,
        original.revision()
    );
}

#[test]
fn window_ownership_prevents_duplicate_groups_and_protected_boundaries_cannot_be_crossed() {
    let mut protected = text("b", "Existing caption");
    if let Block::Text(text) = &mut protected {
        text.kind = TextBlockKind::Caption;
    }
    let section = section(vec![text("a", "Quote"), protected, text("c", "Credit")]);
    let spanning = Proposal::Quote {
        alignment: None,
        body: vec![0, 1],
        attribution: Some(2),
    };
    assert!(validate(&[spanning], &section).is_err());
    let outside_target = Proposal::Quote {
        alignment: None,
        body: vec![0],
        attribution: None,
    };
    assert!(
        validate_window(
            &[outside_target],
            &section,
            &RecognitionRoles::default(),
            2..3,
            0..3
        )
        .is_err()
    );
}

#[test]
fn structured_prompt_examples_match_the_output_types() {
    let examples: Vec<Value> = serde_json::from_str(include_str!("prompt_examples.json")).unwrap();
    assert!(!examples.is_empty());
    for value in examples {
        for group in value["groups"].as_array().unwrap() {
            if group["kind"] == "quote" {
                assert!(group.get("alignment").is_some());
            }
        }
        let response: Response = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            response.groups.len(),
            value["groups"].as_array().unwrap().len()
        );
    }
}

#[test]
fn quote_alignment_survives_annotations_and_applies_only_to_body() {
    use rebook_publication::TextAlignment;
    let mut original = section(vec![text("q", "Quoted text"), text("credit", "An author")]);
    if let Block::Text(text) = &mut original.blocks[0] {
        text.style.align = TextAlignment::Center;
        text.style.authored_alignment = Some(TextAlignment::Center);
    }
    let proposal = Proposal::Quote {
        body: vec![0],
        attribution: Some(1),
        alignment: Some(QuoteAlignment::Start),
    };
    let annotation = annotation(&proposal, &original);
    let restored: Annotation =
        serde_json::from_slice(&serde_json::to_vec(&annotation).unwrap()).unwrap();
    assert_eq!(restored, annotation);
    let mut blocks = original.blocks.clone();
    compose(&mut blocks, &restored);
    let Block::Quote(quote) = &blocks[0] else {
        panic!("missing quote");
    };
    assert_eq!(
        quote.body[0].style.semantic_alignment,
        Some(TextAlignment::Start)
    );
    assert_eq!(quote.body[0].style.align, TextAlignment::Center);
    assert_eq!(
        quote.body[0].style.authored_alignment,
        Some(TextAlignment::Center)
    );
    assert_eq!(
        quote.attribution.as_ref().unwrap().style.semantic_alignment,
        None
    );
    assert_eq!(quote.body[0].source.as_ref(), source(&original.blocks[0]));
    assert!(serde_json::from_value::<Response>(json!({"groups":[{"kind":"quote","body":[0],"attribution":null,"alignment":"arbitrary-css"}]})).is_err());
}

#[test]
fn semantic_request_sends_json_schema_and_structured_instructions() {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        for attempt in 0..2 {
            let started = std::time::Instant::now();
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            started.elapsed() < std::time::Duration::from_secs(5),
                            "request did not arrive"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&mut socket);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["response_format"]["type"], "json_schema");
            let contract = &request["response_format"]["json_schema"];
            assert_eq!(contract["strict"], true);
            assert_eq!(contract["schema"]["additionalProperties"], false);
            let alternatives = contract["schema"]["properties"]["g"]["items"]["anyOf"]
                .as_array()
                .unwrap();
            let item = alternatives
                .iter()
                .find(|item| item["properties"]["k"]["enum"] == json!(["q"]))
                .unwrap();
            assert!(
                alternatives
                    .iter()
                    .any(|item| item["properties"]["k"]["enum"] == json!(["qa"]))
            );
            assert_eq!(item["properties"]["k"]["enum"], json!(["q"]));
            assert_eq!(
                item["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect::<std::collections::BTreeSet<_>>(),
                std::collections::BTreeSet::from(["a", "al", "d", "k"]),
            );
            assert_eq!(item["properties"]["a"]["type"], json!(["integer", "null"]));
            assert!(wire_text(&request["messages"][0]).starts_with("# AI layout"));
            let instructions = wire_text(&request["messages"][0]);
            assert!(!instructions.contains("Compact JSON transport"));
            assert!(instructions.contains("bs=blocks") && !instructions.contains("r=results"));
            assert!(
                item["properties"]["k"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("q=quote")
            );
            let input: Value = serde_json::from_str(&wire_text(&request["messages"][1])).unwrap();
            assert_eq!(input["bs"][0]["i"], 0);
            if attempt == 1 {
                let last = request["messages"].as_array().unwrap().last().unwrap();
                let feedback = wire_text(last);
                assert!(feedback.starts_with("# Correct the response"));
                assert!(feedback.contains("## Structural error") && feedback.contains("99"));
            }
            let result = json!({"groups":[{"kind":"quote_inline","body":[if attempt == 0 {99} else {0}],"credit":"-- A poet","alignment":"center"}],"citations":[],"formulas":[]});
            let body =
                json!({"choices":[{"index":0,"finish_reason":"stop","message":{"content":wire::encode(&result).to_string()}}]})
                    .to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let provider = crate::plugins::AiProvider {
        kind: crate::plugins::AiProviderKind::OpenAi,
        base_url: format!("http://{address}/v1"),
        api_key: "test-key".into(),
        ..Default::default()
    };
    let section = section(vec![text("p", "A line of verse.\n-- A poet")]);
    let input = json!({"target_start":0,"target_end_exclusive":1,"blocks":[section_input_block(&section,0)]});
    let client = crate::http::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap();
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(request_groups(
            &client,
            (&provider, "fixture", ReasoningEffort::High),
            &input,
            &section,
            &RecognitionRoles {
                quotes: true,
                captions: false,
            },
            0..1,
            0..1,
            false,
            &[],
        ));
    server.join().unwrap();
    assert_eq!(result.unwrap().groups.len(), 1);
    let figure = completion_options(&RecognitionRoles {
        quotes: false,
        captions: true,
    });
    assert_eq!(
        figure
            .pointer("/output_schema/properties/groups/items/properties/kind/enum")
            .unwrap(),
        &json!(["figure"])
    );
}

#[test]
#[ignore = "requires local The Hand and configured AI layout model; sends the full fifth chapter"]
fn live_hand_epigraph_with_inline_credit() {
    let book = rebook_formats::open_file(std::env::var("TORTO_SEMANTIC_BOOK").unwrap()).unwrap();
    let source = book.source();
    let index = source
        .book()
        .sections
        .iter()
        .position(|s| s.href.path().contains("_c05_"))
        .unwrap();
    let mut section = source.parse_section(index).unwrap();
    let target = section
        .blocks
        .iter()
        .position(|block| {
            paragraph(block).is_some_and(|p| text_block_text(p).contains("Octavio Paz"))
        })
        .unwrap();
    let range = super::source(&section.blocks[target]).unwrap().clone();
    let settings = PluginSettings::load_default().unwrap();
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(recognize_with_source(
            &section,
            source.book().id.as_str(),
            &settings,
            source.as_ref(),
        ))
        .unwrap();
    assert!(
        result
            .annotations
            .iter()
            .any(|a| matches!(a, Annotation::QuoteInline { body, .. } if body.contains(&range))),
        "Paz epigraph should be recognized without a separate attribution paragraph"
    );
    let alignment = result
        .annotations
        .iter()
        .find_map(|a| match a {
            Annotation::QuoteInline {
                body, alignment, ..
            } if body.contains(&range) => *alignment,
            _ => None,
        })
        .expect("the epigraph should receive an alignment recommendation");
    println!("Recommended epigraph alignment: {alignment:?}");
    let overlay = SemanticLayoutSource::new(source.clone(), source.clone());
    overlay.configure(source.book().id.as_str(), &settings);
    // Exercise the same persisted chapter path used when opening the reader.
    if result.skipped_groups == 0 {
        let cached = overlay.parse_section(index).unwrap();
        assert!(cached.blocks.iter().any(|block| matches!(block, Block::Quote(q) if q.attribution.as_ref().is_some_and(|p| text_block_text(p).contains("Octavio Paz")))), "reader cache must expose the epigraph as a quote");
    }
    assert!(overlay.install(index, result.clone()));
    let displayed = overlay.parse_section(index).unwrap();
    assert!(displayed.blocks.iter().any(|block| matches!(block,Block::Quote(q) if q.attribution.as_ref().is_some_and(|p| text_block_text(p).contains("Octavio Paz")) && q.body.iter().all(|p| p.style.semantic_alignment==Some(alignment.text_alignment())))));
    assert!(displayed.blocks.iter().any(|block| matches!(block, Block::Quote(q) if q.attribution.as_ref().is_some_and(|p| text_block_text(p).contains("Octavio Paz")))));
    for a in &result.annotations {
        compose(&mut section.blocks, a);
    }
    assert!(section.blocks.iter().any(|block| matches!(block, Block::Quote(q) if q.attribution.as_ref().is_some_and(|p| text_block_text(p).contains("Octavio Paz")))));
    println!(
        "Full fifth chapter: Paz epigraph recognized, installed and exposed through the reader source"
    );
}

/// Explicit opt-in: uses local credentials and sends bounded excerpts to the
/// configured gemini/lite model. No credentials or book text are logged.
#[test]
#[ignore = "requires TORTO_SEMANTIC_BOOK and configured gemini/lite; makes paid requests"]
fn live_ramachandran_gemini_lite() {
    let path = std::env::var("TORTO_SEMANTIC_BOOK").expect("set TORTO_SEMANTIC_BOOK");
    let opened = rebook_formats::open_file(path).unwrap();
    let source = opened.source();
    let mut settings = PluginSettings::load_default().unwrap();
    let provider = settings
        .providers
        .iter()
        .find(|p| p.models.iter().any(|m| m.id == "gemini/lite"))
        .expect("gemini/lite must already be configured");
    settings.semantic_layout = SemanticLayoutSettings {
        enabled: true,
        provider: provider.id.clone(),
        model: "gemini/lite".into(),
        ..Default::default()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut report = Vec::new();
    for index in [4, 5, 7, 8, 9, 11, 15] {
        let mut section = source.parse_section(index).unwrap();
        if index != 11 {
            section.blocks.truncate(24);
        }
        let candidates = section
            .blocks
            .iter()
            .filter(|b| paragraph(b).is_some())
            .count();
        let result = runtime.block_on(recognize_with_source(
            &section,
            source.book().id.as_str(),
            &settings,
            source.as_ref(),
        ));
        let input = section
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| input_block(i, b))
            .collect::<Vec<_>>();
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                println!("section {index}: {error}");
                report.push(json!({"section":index,"groups":0,"error":error,"input":input}));
                continue;
            }
        };
        let groups = result
            .annotations
            .iter()
            .filter(|a| {
                !matches!(
                    a,
                    Annotation::InlineCitations { .. }
                        | Annotation::ImageFormula { .. }
                        | Annotation::UnreadableFormula { .. }
                )
            })
            .count();
        // Manually checked against the book, including negative narrative/dialogue
        // paragraphs. Chapter 5 also contains a cartoon caption and a quoted letter.
        let quote = |body: Vec<usize>, attribution| Proposal::Quote {
            body,
            attribution,
            alignment: None,
        };
        let expected = match index {
            4 | 15 => vec![quote(vec![2], Some(3)), quote(vec![4], Some(5))],
            5 => vec![quote(vec![2, 3], Some(4))],
            7 => vec![quote(vec![2], Some(3))],
            8 => vec![
                quote(vec![2], Some(3)),
                Proposal::Figure {
                    images: vec![5],
                    captions: vec![6, 7, 8, 9],
                },
            ],
            9 => vec![quote(vec![3], Some(4))],
            11 => vec![quote(vec![3], Some(4)), quote(vec![5], Some(6))],
            _ => unreachable!(),
        };
        let expected: Vec<_> = expected.iter().map(|p| annotation(p, &section)).collect();
        // This benchmark labels semantic groups; alignment is verified separately.
        let recognized: Vec<_> = result
            .annotations
            .iter()
            .filter(|a| {
                !matches!(
                    a,
                    Annotation::InlineCitations { .. }
                        | Annotation::ImageFormula { .. }
                        | Annotation::UnreadableFormula { .. }
                )
            })
            .cloned()
            .map(|mut a| {
                if let Annotation::Quote { alignment, .. } = &mut a {
                    *alignment = None;
                }
                a
            })
            .collect();
        let matches_expected =
            expected.len() == groups && expected.iter().all(|a| recognized.contains(a));
        let no_false_positives = recognized.iter().all(|a| expected.contains(a));
        // Explicitly sourced epigraphs and the caption must work. The former
        // unattributed-letter positive is now a negative example by design.
        let required_found = expected
            .iter()
            .filter(|a| {
                !matches!(
                    a,
                    Annotation::Quote {
                        attribution: None,
                        ..
                    }
                )
            })
            .all(|a| recognized.contains(a));
        let missed = expected.iter().filter(|a| !recognized.contains(a)).count();
        let mut composed = section.blocks.clone();
        for a in &result.annotations {
            compose(&mut composed, a);
        }
        let entry = json!({"section":index,"candidates":candidates,"groups":groups,"matches_expected":matches_expected,"no_false_positives":no_false_positives,"required_found":required_found,"missed":missed,"annotations":result.annotations,"input":input,
            "before":section.blocks.iter().map(|b| match b {Block::Text(t)=>format!("{:?}",t.kind),_=>format!("{:?}",std::mem::discriminant(b))}).collect::<Vec<_>>()});
        println!(
            "section {index}: {candidates} candidates, {groups} new semantic groups, {missed} missed benchmark groups"
        );
        report.push(entry);
    }
    if let Ok(path) = std::env::var("TORTO_SEMANTIC_REPORT") {
        crate::persistence::write_json_atomic(std::path::Path::new(&path), &report).unwrap();
    }
    assert!(
        report.iter().all(|r| r.get("error").is_none()),
        "recognition errors; inspect the report"
    );
    assert!(
        report
            .iter()
            .all(|r| r["no_false_positives"] == true && r["required_found"] == true),
        "false positive or missing chapter epigraph/caption; inspect report"
    );
    assert!(
        report
            .iter()
            .filter(|r| r["groups"].as_u64().unwrap() > 0)
            .count()
            >= 4,
        "expected missing epigraphs in multiple chapters"
    );
}

#[test]
fn unified_request_returns_groups_and_citations_in_one_call() {
    use std::io::{BufRead, Read, Write};
    let mut section = section(vec![
        text("p", "Evidence (Smith, 2020). Rate x = y."),
        text("q", "A line of verse.\n-- A poet"),
        image("img"),
        text("caption", "Figure 1. A diagram."),
        text("context", "Other (Jones, 2022)."),
    ]);
    let Block::Text(heading) = &mut section.blocks[4] else {
        unreachable!()
    };
    heading.kind = TextBlockKind::Heading(2);
    let candidates = citations::window_candidates(&section, 0..4);
    assert_eq!(candidates.len(), 1);
    let source = picture_source(section.clone());
    let evidence = figure_captions::evidence(source.as_ref(), &section, 0..4, 0..5);
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].0, 2);
    let roles = RecognitionRoles::default();
    let input = unified_window_input(&section, &roles, 0..4, 0..5, &candidates);
    assert_eq!(input["targets"]["classify_citations"], json!(["c0_0_0"]));
    assert_eq!(input["blocks"][4]["citation_candidates"], json!([]));
    assert!(validate_citation_ids(&["c4_0_0".into()], &candidates).is_err());
    assert!(validate_citation_ids(&["c0_0_0".into(), "c0_0_0".into()], &candidates).is_err());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = std::io::BufReader::new(&mut socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request["reasoning_effort"], "high");
        let schema = &request["response_format"]["json_schema"]["schema"];
        assert!(
            !schema["properties"]["g"]["items"]
                .to_string()
                .contains("section_heading")
        );
        assert_eq!(
            request["response_format"]["json_schema"]["schema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["c", "f", "g"])
        );
        let content = &request["messages"][1]["content"];
        assert!(content[1]["text"].as_str().unwrap().contains("block ID 2"));
        let picture = content[2]["image_url"]["url"].as_str().unwrap();
        let image = request_images::decode_url(picture).unwrap().into_rgb8();
        let [red, green, blue] = image.get_pixel(image.width() / 2, image.height() / 2).0;
        assert!(red > 200 && green < 40 && blue < 40);
        let input: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        let input = wire::decode(&input);
        assert_eq!(input["blocks"][0]["citation_candidates"][0]["id"], "c0_0_0");
        assert_eq!(input["quotes_enabled"], true);
        assert_eq!(input["captions_enabled"], true);
        let mut response = json!({"groups":[{"kind":"quote_inline","body":[1],"credit":"-- A poet","alignment":"start"},{"kind":"figure","images":[2],"captions":[3]}],"citations":["c0_0_0"],"formulas":[{"block":0,"paragraph":0,"original":"x = y","latex":"x=y","before":"","after":""}]});
        let duplicate = response["groups"][0].clone();
        response["groups"].as_array_mut().unwrap().push(duplicate);
        response["citations"]
            .as_array_mut()
            .unwrap()
            .push(json!("c0_0_0"));
        let duplicate = response["formulas"][0].clone();
        response["formulas"].as_array_mut().unwrap().push(duplicate);
        let body = json!({"choices":[{"index":0,"finish_reason":"stop","message":{"content":wire::encode(&response).to_string()}}]})
            .to_string();
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        // Listener drops after this one response. A second pass would fail.
    });
    let provider = crate::plugins::AiProvider {
        kind: crate::plugins::AiProviderKind::OpenAi,
        base_url: format!("http://{address}/v1"),
        api_key: "fixture".into(),
        ..Default::default()
    };
    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(request_groups(
            &crate::http::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            (&provider, "fixture", ReasoningEffort::High),
            &input,
            &section,
            &roles,
            0..4,
            0..5,
            false,
            &evidence,
        ))
        .unwrap();
    server.join().unwrap();
    assert_eq!(result.groups.len(), 2);
    assert_eq!(result.citations, ["c0_0_0"]);
    assert_eq!(result.formulas.len(), 1);
    let mut annotations = citations::window_annotations(&candidates, &result.citations);
    annotations
        .extend(resolve_text_formulas(&section, 0..4, &result.formulas, &result.citations).0);
    assert!(citations::validate_annotations(&section, &annotations));
    let mut displayed = section.clone();
    for a in &annotations {
        compose(&mut displayed.blocks, a);
    }
    for group in &result.groups {
        compose(&mut displayed.blocks, &annotation(group, &section));
    }
    let inputs = crate::plugins::prepare_translation_inputs(&displayed, false);
    assert!(inputs[0].0.text.contains("<t-math-0/>"));
    assert!(
        inputs[0]
            .0
            .text
            .contains("<citation id=\"1\">(Smith, 2020)</citation>")
    );
}

#[test]
fn layout_reasoning_defaults_roundtrips_and_changes_cache_identity() {
    let old: SemanticLayoutSettings =
        serde_json::from_value(json!({"enabled":true,"provider":"old","model":"old"})).unwrap();
    assert_eq!(old.reasoning_effort, ReasoningEffort::None);
    let mut settings = PluginSettings::default().with_test_model();
    settings.providers[0].kind = crate::plugins::AiProviderKind::OpenAi;
    settings.providers[0].api_key = "fixture".into();
    settings.providers[0].base_url = "http://127.0.0.1:9/v1".into();
    settings.semantic_layout.enabled = true;
    settings.semantic_layout.provider = settings.providers[0].id.clone();
    settings.semantic_layout.model = settings.providers[0].models[0].id.clone();
    let original = recognition_identity("reasoning-fixture", &settings).unwrap();
    settings.semantic_layout.reasoning_effort = ReasoningEffort::High;
    assert_ne!(
        recognition_identity("reasoning-fixture", &settings).unwrap(),
        original
    );
    let restored: SemanticLayoutSettings =
        serde_json::from_value(serde_json::to_value(&settings.semantic_layout).unwrap()).unwrap();
    assert_eq!(restored.reasoning_effort, ReasoningEffort::High);
}

#[test]
fn window_schema_only_allows_roles_with_eligible_blocks() {
    let s = section(vec![image("img")]);
    let roles = window_roles(&s, &RecognitionRoles::default(), 0..1, 0..1);
    assert!(!roles.quotes && roles.captions);
    let schema = completion_options(&roles)["output_schema"].clone();
    assert_eq!(
        schema["properties"]["groups"]["items"]["properties"]["kind"]["enum"],
        json!(["figure"])
    );
    let prompt = window_prompt(&s, &RecognitionRoles::default(), 0..1, 0..1);
    assert!(!prompt.contains("## Headings") && !prompt.contains("## Quotations"));
    assert!(prompt.contains("## Captions"));

    let roles = window_roles(
        &s,
        &RecognitionRoles {
            quotes: true,
            captions: false,
        },
        0..1,
        0..1,
    );
    let schema = completion_options(&roles)["output_schema"].clone();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(validator.is_valid(&json!({"groups":[],"citations":[],"formulas":[]})));
    assert!(!validator.is_valid(&json!({"groups":[{}],"citations":[],"formulas":[]})));
    assert!(
        schema["properties"]["groups"]["items"]
            .get("anyOf")
            .is_none()
    );
}

#[test]
fn empty_citation_candidates_require_empty_ids_without_extracting_bibliography() {
    let mut note = text(
        "references",
        "For the classic account, see Marshall McLuhan, The Gutenberg Galaxy (Toronto: The University of Toronto Press, 1962).",
    );
    let Block::Text(block) = &mut note else {
        unreachable!()
    };
    block.kind = TextBlockKind::FootnoteDefinition;
    let s = section(vec![note]);
    let candidates = citations::window_candidates(&s, 0..1);
    assert!(candidates.is_empty());
    let roles = RecognitionRoles::default();
    let input = unified_window_input(&s, &roles, 0..1, 0..1, &candidates);
    let compact = wire::encode(&input);
    assert_eq!(compact["tg"]["ci"], json!([]));
    assert_eq!(compact["bs"][0]["cc"], json!([]));
    assert_eq!(compact["bs"][0]["ty"], json!("pb"));
    let prompt = wire::instructions(&window_prompt(&s, &roles, 0..1, 0..1), [&input]);
    assert!(!prompt.contains("## Inline citations"));
    assert!(prompt.contains("Return only candidate IDs in `c`, never citation text."));
    assert!(prompt.contains("Return `c: []` when `tg.ci` is empty."));
    let schema = wire::options(&completion_options(&roles));
    let citations = &schema["output_schema"]["properties"]["c"];
    assert!(
        citations["description"]
            .as_str()
            .unwrap()
            .contains("`tg.ci`")
    );
    assert!(
        citations["items"]["description"]
            .as_str()
            .unwrap()
            .contains("`cc`")
    );
    assert!(validate_citation_ids(&[], &candidates).is_ok());
    assert!(
        validate_citation_ids(
            &["Marshall McLuhan, The Gutenberg Galaxy".into()],
            &candidates
        )
        .is_err()
    );
}

#[test]
fn manual_scope_reopens_with_automatic_ai_disabled_and_preserves_model_identity() {
    let raw=section(vec![text("q1","First quotation"),text("q2","Second quotation"),text("p","Claim (Just & Carpenter, 1992).")]);
    let original=original_source(raw.clone());
    let mut settings=PluginSettings::default();
    settings.providers=vec![crate::plugins::AiProvider {
        id:"local-test".into(),base_url:"https://example.invalid/v1".into(),api_key:"test-only".into(),
        models:vec![crate::plugins::AiModelConfig::language("layout-test")],..Default::default()
    }];
    settings.semantic_layout.provider="local-test".into();settings.semantic_layout.model="layout-test".into();
    settings.semantic_layout.enabled=false;
    let id=format!("manual-reopen-{}",uuid::Uuid::new_v4());
    let source=SemanticLayoutSource::new(original.clone(),original.clone());
    assert!(source.configure_presentation(&id,&settings,true));
    let scoped=scope_section(&raw,0..2);
    let result=Recognition {fingerprint:fingerprint(&scoped),formulas_checked:true,image_text_revision:formulas::TEXT_REVISION,skipped_groups:0,
        annotations:vec![annotation(&Proposal::Quote {body:vec![0,1],attribution:None,alignment:None},&raw)]};
    assert!(source.install_scope(0,&fingerprint(&raw),0..2,result));
    assert!(!source.configure_presentation(&id,&settings,true),"identical presentation must retain installed scopes");
    let identity=source.cache_identity.read().unwrap().clone().unwrap();
    let path=scope_presentation_path(&identity,&fingerprint(&raw)).unwrap();
    assert!(path.exists());
    drop(source);
    let reopened=SemanticLayoutSource::new(original.clone(),original);
    reopened.configure_presentation(&id,&settings,true);
    let displayed=reopened.parse_section(0).unwrap();
    assert!(matches!(&displayed.blocks[0],Block::Quote(q) if q.body.len()==2));
    assert!(!settings.semantic_layout.enabled,"restoring presentation must not enable automatic model requests");
    settings.semantic_layout.model="different-model".into();
    reopened.configure_presentation(&id,&settings,true);
    assert!(!matches!(reopened.parse_section(0).unwrap().blocks[0],Block::Quote(_)),"another model cannot reuse manual results");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn caption_window_retries_with_text_for_a_text_only_model() {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        for attempt in 0..2 {
            let mut socket = loop {
                if let Ok((socket, _)) = listener.accept() {
                    break socket;
                }
                assert!(std::time::Instant::now() < deadline, "no caption request");
                std::thread::sleep(Duration::from_millis(5));
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = std::io::BufReader::new(&mut socket);
            let length = reader.by_ref().lines().take_while(|line| !line.as_ref().unwrap().is_empty())
                .filter_map(|line| line.unwrap().to_ascii_lowercase().strip_prefix("content-length:").map(|value| value.trim().parse::<usize>().unwrap()))
                .last().unwrap();
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            let content = &request["messages"][1]["content"];
            let (status, body) = if attempt == 0 {
                assert!(content[2]["image_url"]["url"].as_str().unwrap().starts_with(request_images::JPEG_PREFIX));
                ("400 Bad Request", json!({"error":{"message":"This model does not support image input"}}))
            } else {
                assert!(content.is_string());
                let result = json!({"groups":[{"kind":"figure","images":[0],"captions":[1]}],"citations":[],"formulas":[]});
                ("200 OK", json!({"choices":[{"index":0,"finish_reason":"stop","message":{"content":wire::encode(&result).to_string()}}]}))
            };
            let body = body.to_string();
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut settings = PluginSettings::default().with_test_model();
    let provider = &mut settings.providers[0];
    provider.base_url = format!("http://{address}/v1");
    settings.semantic_layout.enabled = true;
    settings.semantic_layout.provider = provider.id.clone();
    settings.semantic_layout.model = provider.models[0].id.clone();
    let section = section(vec![image("img"), text("caption", "Figure 1. A red square")]);
    let source = picture_source(section.clone());
    let client = crate::http::builder().build().unwrap();
    let (groups, skipped) = tokio::runtime::Runtime::new().unwrap().block_on(recognize_windows(
        &client, &settings, &section, "caption-text-fallback", &fingerprint(&section), 0..1, true,
        None, Some(source.as_ref()),
    )).unwrap();
    server.join().unwrap();
    assert_eq!(skipped, 0);
    assert!(matches!(groups.as_slice(), [Annotation::Figure { captions, .. }] if captions[0].start.node == "caption"));
}
