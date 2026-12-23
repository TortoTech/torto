use super::*;
use rebook_publication::{ImageFormula, InlineImageRun};
#[cfg(test)]
use resvg::tiny_skia::{Pixmap, Transform};

pub(super) fn only_formula(block: &TextBlock) -> Option<(&InlineImageRun, Option<String>)> {
    let mut image = None;
    let mut label = String::new();
    for inline in &block.content {
        match inline {
            Inline::Image(run) if image.is_none() && run.image.ocr_text.is_none() => image = Some(run.as_ref()),
            Inline::Text(run) => label.push_str(&run.text),
            Inline::Break => label.push(' '),
            _ => return None,
        }
    }
    let label = label.trim();
    if label.is_empty() {
        let image = image?;
        return image.image.formula.as_ref().map(|_| (image, None));
    }
    let inner = label
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| label.strip_prefix('（').and_then(|s| s.strip_suffix('）')))?;
    if inner.len() > 24
        || !inner
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | ' '))
    {
        return None;
    }
    Some((image?, Some(label.to_owned())))
}

pub(super) fn inline(
    formula: &ImageFormula,
    scale: f32,
    typography: &ReaderTypography,
    color: Rgba,
    width: f32,
    fonts: formula_raster::Fonts<'_>,
    original: RasterImage,
    id: u64,
    index: usize,
    deferred: Option<(&dyn BookSource, u64)>,
) -> Result<PreparedInlineImage, String> {
    if formula.equation_number.is_some() {
        return Err("Numbered formula requires a display row".into());
    }
    let math = MathRun {
        original: None,
        source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
        display: false,
        size_scale: scale,
    };
    let prepared = formula_raster::prepare(&math, typography, color, width, fonts, deferred)?;
    let (box_height, offset_y) = prepared.vertical_metrics(prepared.height);
    let (image, w, h) = prepared.into_tuple();
    Ok(PreparedInlineImage {
        formula_presentation: Some(FormulaPresentation {
            original,
            source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
        }),
        id,
        index,
        image,
        width: w,
        height: h,
        box_height,
        offset_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebook_publication::{
        Book, Metadata, PublicationId, RasterResource, Resource, SourceAnchor, SpineItemId,
    };
    struct Source(Book);
    impl BookSource for Source {
        fn book(&self) -> &Book {
            &self.0
        }
        fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
            unreachable!()
        }
        fn resource(&self, _: &PublicationUrl) -> Result<Resource, PublicationError> {
            unreachable!()
        }
        fn raster_resource(
            &self,
            _: &PublicationUrl,
        ) -> Result<Option<RasterResource>, PublicationError> {
            Ok(Some(RasterResource {
                width: 60,
                height: 24,
                pixels: vec![255; 60 * 24 * 4].into(),
            }))
        }
    }

    #[test]
    fn display_formula_padding_survives_narrow_and_numbered_rows() {
        let source = Source(Book {
            id: PublicationId::new("formula-padding").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: Vec::new(),
            table_of_contents: Vec::new(),
        });
        let formulas = [
            r"S_i(p^*,t)=\max\left[\sum_b\mathrm{difference}_{cbi}(p^*,t)\right]",
            r"\frac{\sum_{i=1}^{n}x_i^2}{1+\sqrt{x}}",
            r"\begin{pmatrix}a&b\\c&d\\e&f\end{pmatrix}",
            r"\begin{aligned}P(W)&=P(w_1,w_2,\ldots,w_n)\\&=P(w_1)\prod_{i=2}^{n}P(w_i\mid w_1,\ldots,w_{i-1})\end{aligned}",
            r"x=1", // Exercise the original raster, without AI recognition.
        ];
        let mut engine = LayoutEngine::new();
        for width in [200, 480] {
            for font_size in [18.0, 32.0] {
                for numbered in [false, true] {
                    for (index, latex) in formulas.iter().enumerate() {
                        let block = Block::Image(ImageBlock {
                            decoration: None,
                            href: PublicationUrl::parse("formula.png").unwrap(),
                            alt: String::new(),
                            style: Default::default(),
                            source: None,
                            text_layer: None,
                            ocr_text: None,
                            formula_image: true,
                            formula: Some(ImageFormula {
                                latex: (*latex).into(),
                                equation_number: numbered.then(|| "3.1".into()),
                            }),
                        });
                        // The EPUB stores equations as an inline GIF followed
                        // by a separate number, rather than a block image.
                        let original_numbered = numbered && index == 4;
                        let block = if numbered && index >= 3 {
                            let Block::Image(mut image) = block else {
                                unreachable!()
                            };
                            image.formula.as_mut().unwrap().equation_number = None;
                            if original_numbered {
                                image.formula = None;
                            }
                            Block::Text(TextBlock {
                                kind: TextBlockKind::Paragraph,
                                content: vec![
                                    Inline::Image(Box::new(InlineImageRun {
                                        image,
                                        size_scale: 1.0,
                                        intrinsic_sizing: original_numbered,
                                        presentation: false,
                                        vertical_align: InlineImageAlignment::Middle,
                                    })),
                                    Inline::Text(TextRun {
                                        text: " (2.8)".into(),
                                        style: Default::default(),
                                        link: None,
                                    }),
                                ],
                                style: Default::default(),
                                source: None,
                            })
                        } else {
                            block
                        };
                        let mut style = ReaderStyle {
                            typesetting: ReaderTypesetting::unified(),
                            spread: SpreadMode::Single,
                            horizontal_margin: 12.0,
                            ..Default::default()
                        };
                        style.typography.font_size = font_size;
                        let after = Block::Text(TextBlock {
                            kind: TextBlockKind::Paragraph,
                            content: vec![Inline::Text(TextRun {
                                text: "Following paragraph".into(),
                                style: Default::default(),
                                link: None,
                            })],
                            style: Default::default(),
                            source: None,
                        });
                        let layout = engine
                            .layout_blocks(
                                &source,
                                &[block, after],
                                LayoutViewport::new(width, 1200).unwrap(),
                                &style,
                            )
                            .unwrap();
                        let placed = layout
                            .pages
                            .iter()
                            .flat_map(|page| &page.items)
                            .find_map(|item| {
                                if let PageItem::Image(image) = item {
                                    Some(image)
                                } else {
                                    None
                                }
                            })
                            .unwrap();
                        assert_eq!(
                            placed.formula_presentation.is_some(),
                            !original_numbered,
                            "{latex}"
                        );
                        let after = layout
                            .pages
                            .iter()
                            .flat_map(|page| &page.items)
                            .find_map(|item| {
                                if let PageItem::Text(text) = item {
                                    Some(text)
                                } else {
                                    None
                                }
                            })
                            .unwrap();
                        let after_top = after.origin_y
                            + after
                                .layout
                                .get(after.lines.start)
                                .unwrap()
                                .metrics()
                                .block_min_coord;
                        assert!(
                            after_top >= placed.y + placed.height,
                            "image overlaps following paragraph"
                        );
                        let raster = &placed.image;
                        let ink = raster
                            .pixels
                            .chunks_exact(4)
                            .enumerate()
                            .filter(|(_, pixel)| pixel[3] > 16)
                            .map(|(i, _)| {
                                (
                                    (i % raster.width as usize) as u32,
                                    (i / raster.width as usize) as u32,
                                )
                            })
                            .collect::<Vec<_>>();
                        assert!(!ink.is_empty());
                        let left = ink.iter().map(|p| p.0).min().unwrap() as f32 * placed.width
                            / raster.width as f32;
                        let right = (raster.width - 1 - ink.iter().map(|p| p.0).max().unwrap())
                            as f32
                            * placed.width
                            / raster.width as f32;
                        let top = ink.iter().map(|p| p.1).min().unwrap() as f32 * placed.height
                            / raster.height as f32;
                        let bottom = (raster.height - 1 - ink.iter().map(|p| p.1).max().unwrap())
                            as f32
                            * placed.height
                            / raster.height as f32;
                        assert!(
                            left >= 5.5 && right >= 5.5 && top >= 3.5 && bottom >= 3.5,
                            "width={width} font={font_size} number={numbered}: [{left}, {right}, {top}, {bottom}]"
                        );
                        assert!(placed.x >= 0.0 && placed.x + placed.width <= width as f32 + 0.1);
                        if width == 480
                            && font_size == 18.0
                            && !numbered
                            && index == 0
                            && let Some(path) = std::env::var_os("TORTO_FORMULA_PADDING_PREVIEW")
                        {
                            let pixels = Pixmap::from_vec(
                                raster.pixels.to_vec(),
                                resvg::tiny_skia::IntSize::from_wh(raster.width, raster.height)
                                    .unwrap(),
                            )
                            .unwrap();
                            let mut preview = Pixmap::new(raster.width, raster.height).unwrap();
                            preview.fill(resvg::tiny_skia::Color::from_rgba8(250, 249, 246, 255));
                            preview.draw_pixmap(
                                0,
                                0,
                                pixels.as_ref(),
                                &resvg::tiny_skia::PixmapPaint::default(),
                                Transform::identity(),
                                None,
                            );
                            let border = resvg::tiny_skia::PathBuilder::from_rect(
                                resvg::tiny_skia::Rect::from_xywh(
                                    2.0,
                                    2.0,
                                    raster.width as f32 - 4.0,
                                    raster.height as f32 - 4.0,
                                )
                                .unwrap(),
                            );
                            let mut paint = resvg::tiny_skia::Paint::default();
                            paint.set_color_rgba8(66, 139, 103, 255);
                            preview.stroke_path(
                                &border,
                                &paint,
                                &resvg::tiny_skia::Stroke {
                                    width: 4.0,
                                    ..Default::default()
                                },
                                Transform::identity(),
                                None,
                            );
                            preview.save_png(path).unwrap();
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn generated_display_formula_collapses_prose_gap_and_has_no_baseline_shift() {
        let source = Source(Book {
            id: PublicationId::new("text-formula-gaps").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: vec![],
            table_of_contents: vec![],
        });
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(include_bytes!(
            "../../../assets/fonts/Literata-opsz-wght.ttf"
        )))]);
        for size in [18.0, 32.0] {
            let mut style = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                spread: SpreadMode::Single,
                ..Default::default()
            };
            style.typography.font_size = size;
            let prose = TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: "The sine is defined geometrically as".into(),
                    style: Default::default(),
                    link: None,
                })],
                style: Default::default(),
                source: None,
            };
            let formula = TextBlock {
                content: vec![Inline::Math(MathRun {
                    source: rebook_publication::MathSource::from_latex(r"\sin\theta=\frac{y}{r}.".into()),
                    display: true,
                    size_scale: 1.0,
                    original: Some(vec![TextRun {
                        text: "sin theta = y/r.".into(),
                        style: Default::default(),
                        link: None,
                    }]),
                })],
                ..prose.clone()
            };
            let layout = engine
                .layout_blocks(
                    &source,
                    &[
                        Block::Text(prose.clone()),
                        Block::Text(formula),
                        Block::Text(prose),
                    ],
                    LayoutViewport::new(800, 1600).unwrap(),
                    &style,
                )
                .unwrap();
            let texts: Vec<_> = layout.pages[0]
                .items
                .iter()
                .filter_map(|item| {
                    if let PageItem::Text(text) = item {
                        Some(text)
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(texts.len(), 3);
            let before = texts[0];
            let formula = texts[1];
            assert_eq!(formula.inline_images.len(), 1);
            assert_eq!(formula.inline_images[0].offset_y, 0.0);
            let last = before.layout.get(before.lines.end - 1).unwrap();
            let metrics = last.metrics();
            let bottom = before.origin_y
                + metrics
                    .block_max_coord
                    .max(metrics.block_min_coord + metrics.line_height);
            let first = formula.layout.get(formula.lines.start).unwrap();
            let gap = formula.origin_y + first.metrics().block_min_coord - bottom;
            assert!(
                (gap - size * style.typesetting.media_gap_em).abs() < 1.0,
                "the prose gap must collapse into the formula gap: size={size}, gap={gap}"
            );
        }
    }

    #[test]
    fn image_gaps_use_the_paragraph_end_after_discretionary_hyphens() {
        let source = Source(Book {
            id: PublicationId::new("image-gap-test").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: vec![],
            table_of_contents: vec![],
        });
        let paragraph = |value: &str| {
            Block::Text(TextBlock {
                kind: TextBlockKind::Paragraph,
                content: vec![Inline::Text(TextRun {
                    text: value.into(),
                    style: TextStyle {
                        language: rebook_publication::TextLanguage::EnglishUs,
                        ..Default::default()
                    },
                    link: None,
                })],
                style: Default::default(),
                source: None,
            })
        };
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(include_bytes!(
            "../../../assets/fonts/Literata-opsz-wght.ttf"
        )))]);
        for formula in [false, true] {
            let image = Block::Image(ImageBlock {
                decoration: None,
                ocr_text: None,
                formula_image: formula,
                formula: formula.then(|| ImageFormula {
                    latex: "x=1".into(),
                    equation_number: None,
                }),
                href: PublicationUrl::parse("math.png").unwrap(),
                alt: String::new(),
                style: Default::default(),
                source: None,
                text_layer: None,
            });
            let blocks = [
                paragraph(
                    "Extraordinary typographical considerations improve international readability and representation. These productions identify configurations of letters:",
                ),
                image,
                paragraph("The following paragraph explains the result."),
            ];
            let style = ReaderStyle {
                typesetting: ReaderTypesetting::unified(),
                spread: SpreadMode::Single,
                horizontal_margin: 0.0,
                ..ReaderStyle::default()
            };
            let mut covered = false;
            for width in (120..=260).step_by(10) {
                let layout = engine
                    .layout_blocks(
                        &source,
                        &blocks,
                        LayoutViewport::new(width, 1600).unwrap(),
                        &style,
                    )
                    .unwrap();
                let items = &layout.pages[0].items;
                let image_index = items
                    .iter()
                    .position(|i| matches!(i, PageItem::Image(_)))
                    .unwrap();
                if !items[..image_index].iter().any(|i|matches!(i,PageItem::Text(t) if t.source.is_none() && t.text.as_ref()=="\u{2010}")) {continue;}
                let PageItem::Text(before) = &items[0] else {
                    panic!()
                };
                let PageItem::Image(image) = &items[image_index] else {
                    panic!()
                };
                let PageItem::Text(after) = &items[image_index + 1] else {
                    panic!()
                };
                let line = before.layout.get(before.lines.end - 1).unwrap();
                let last = line.metrics();
                let bottom = before.origin_y
                    + last
                        .block_max_coord
                        .max(last.block_min_coord + last.line_height);
                let top = after.origin_y
                    + after
                        .layout
                        .get(after.lines.start)
                        .unwrap()
                        .metrics()
                        .block_min_coord;
                let gap_before = image.y - bottom;
                let gap_after = top - image.y - image.height;
                assert!(
                    (gap_before - gap_after).abs() < 0.01,
                    "formula={formula}, width={width}: before={gap_before}, after={gap_after}"
                );
                assert!(
                    gap_before + 0.01
                        >= style.typography.font_size * style.typesetting.media_gap_em
                );
                covered = true;
                break;
            }
            assert!(
                covered,
                "fixture must exercise hyphenated prose before the image"
            );
        }
    }

    #[test]
    fn formulas_preserve_originals_and_numbers_and_fall_back_when_invalid() {
        let source = Source(Book {
            id: PublicationId::new("formula-test").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: vec![],
            table_of_contents: vec![],
        });
        let anchor = SourceAnchor {
            spine: SpineItemId::new("chapter").unwrap(),
            node: "formula".into(),
            text_offset: 0,
        };
        let range = SourceRange {
            start: anchor.clone(),
            end: anchor,
        };
        let image = ImageBlock {
            decoration: None,
            ocr_text: None,
            formula_image: true,
            formula: Some(ImageFormula {
                latex: r"P_i=\frac{e^{U_i/t}}{\sum_j e^{U_j/t}}".into(),
                equation_number: None,
            }),
            href: PublicationUrl::parse("math.png").unwrap(),
            alt: "original".into(),
            style: Default::default(),
            source: Some(range.clone()),
            text_layer: None,
        };
        let mut engine = LayoutEngine::with_fonts([ReaderFontBlob::new(Arc::new(include_bytes!(
            "../../../assets/fonts/Literata-opsz-wght.ttf"
        )))]);
        for unified in [false, true] {
            let mut style = ReaderStyle {
                spread: SpreadMode::Single,
                horizontal_margin: 12.0,
                ..ReaderStyle::default()
            };
            if unified {
                style.typesetting = ReaderTypesetting::unified();
            }
            let result = engine
                .layout_blocks(
                    &source,
                    &[Block::Image(image.clone())],
                    LayoutViewport::new(600, 600).unwrap(),
                    &style,
                )
                .unwrap();
            let placed = result
                .pages
                .iter()
                .flat_map(|p| &p.items)
                .find_map(|i| match i {
                    PageItem::Image(i) => Some(i),
                    _ => None,
                })
                .unwrap();
            assert_eq!(placed.source, Some(range.clone()));
            assert!(
                placed.formula_presentation.is_some(),
                "known formulas keep copyable text in either presentation mode"
            );
            if !unified {
                assert_eq!((placed.image.width, placed.image.height), (60, 24));
            }
            if let Some(f) = &placed.formula_presentation {
                assert_eq!((f.original.width, f.original.height), (60, 24));
                assert_eq!(f.source.as_latex(), Some(image.formula.as_ref().unwrap().latex.as_str()));
            }
        }
        let run = InlineImageRun {
            image: image.clone(),
            size_scale: 1.0,
            intrinsic_sizing: true,
            vertical_align: InlineImageAlignment::Baseline,
            presentation: false,
        };
        let numbered = TextBlock {
            kind: TextBlockKind::Paragraph,
            style: Default::default(),
            source: Some(range.clone()),
            content: vec![
                Inline::Image(Box::new(run.clone())),
                Inline::Text(TextRun {
                    text: " (A.2)".into(),
                    style: Default::default(),
                    link: None,
                }),
            ],
        };
        assert!(is_display_formula(&numbered));
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            spread: SpreadMode::Single,
            horizontal_margin: 12.0,
            ..ReaderStyle::default()
        };
        let result = engine
            .layout_blocks(
                &source,
                &[Block::Text(numbered)],
                LayoutViewport::new(600, 600).unwrap(),
                &style,
            )
            .unwrap();
        let placed = result
            .pages
            .iter()
            .flat_map(|p| &p.items)
            .find_map(|i| match i {
                PageItem::Image(i) => Some(i),
                _ => None,
            })
            .unwrap();
        assert!(
            placed.width > 500.0,
            "equation label uses the right edge of the display row"
        );
        let mut paragraph = TextBlock {
            kind: TextBlockKind::Paragraph,
            style: Default::default(),
            source: Some(range),
            content: vec![
                Inline::Text(TextRun {
                    text: "Before ".into(),
                    style: Default::default(),
                    link: None,
                }),
                Inline::Image(Box::new(run)),
                Inline::Text(TextRun {
                    text: " after.".into(),
                    style: Default::default(),
                    link: None,
                }),
            ],
        };
        assert!(!is_display_formula(&paragraph));
        for valid in [true, false] {
            if !valid {
                let Inline::Image(i) = &mut paragraph.content[1] else {
                    panic!()
                };
                // MathRax 0.1.0 accepts a truncated \frac{ without a diagnostic.
                // Use an unclosed raw argument to exercise the image fallback.
                i.image.formula.as_mut().unwrap().latex = r"\text{".into();
            }
            let result = engine
                .layout_blocks(
                    &source,
                    &[Block::Text(paragraph.clone())],
                    LayoutViewport::new(600, 600).unwrap(),
                    &style,
                )
                .unwrap();
            let inline = result
                .pages
                .iter()
                .flat_map(|p| &p.items)
                .filter_map(|i| match i {
                    PageItem::Text(t) => Some(t),
                    _ => None,
                })
                .flat_map(|t| t.inline_images.iter())
                .next()
                .unwrap();
            assert_eq!(inline.formula_presentation.is_some(), valid);
            if !valid {
                assert_eq!((inline.image.width, inline.image.height), (60, 24));
            }
        }
    }
}

pub(super) fn padded_display_row(
    body: (RasterImage, f32, f32),
    number: Option<(RasterImage, f32, f32)>,
    inner_width: f32,
    page_height: f32,
    pad_x: f32,
    pad_y: f32,
    stacked: bool,
) -> Option<(RasterImage, f32, f32)> {
    let (body, mut bw, mut bh) = body;
    let available_height = (page_height - pad_y * 2.0).max(1.0);
    let number = number.map(|(image, w, h)| {
        let scale = (available_height * if stacked { 0.3 } else { 1.0 } / h).min(1.0);
        (image, w * scale, h * scale)
    });
    let stack_gap = if stacked {
        (available_height * 0.1).min(6.0)
    } else {
        0.0
    };
    let label_height = number.as_ref().map_or(0.0, |(_, _, height)| *height);
    let body_height = if stacked {
        (available_height - label_height - stack_gap).max(1.0)
    } else {
        available_height
    };
    let scale = (body_height / bh).min(1.0);
    bw *= scale;
    bh *= scale;
    let content_height = if stacked {
        bh + stack_gap + label_height
    } else {
        bh.max(label_height)
    };
    let content_width = if number.is_some() { inner_width } else { bw };
    let width = content_width + pad_x * 2.0;
    let height = content_height + pad_y * 2.0;
    let mut layers = vec![formula_raster::Placement {
        image: body,
        x: pad_x + (content_width - bw) * 0.5,
        y: pad_y
            + if stacked {
                0.0
            } else {
                (content_height - bh) * 0.5
            },
        width: bw,
        height: bh,
    }];
    if let Some((number, w, h)) = number {
        layers.push(formula_raster::Placement {
            image: number,
            x: pad_x + content_width - w,
            y: pad_y
                + if stacked {
                    bh + stack_gap
                } else {
                    (content_height - h) * 0.5
                },
            width: w,
            height: h,
        });
    }
    Some((
        formula_raster::compose(width, height, layers)?,
        width,
        height,
    ))
}

impl LayoutEngine {
    pub(super) fn push_formula_image(
        &mut self,
        paginator: &mut Paginator,
        source: &dyn BookSource,
        image: &ImageBlock,
        owner: Option<SourceRange>,
        number: Option<&str>,
        original_run: Option<&InlineImageRun>,
        style: &ReaderStyle,
        width: f32,
    ) -> Result<bool, LayoutError> {
        let formula = image.formula.as_ref()
            .filter(|_| style.typesetting.mode == TypesettingMode::Unified);
        if formula.is_none() && (number.is_none() || original_run.is_none()) {
            return Ok(false);
        }
        // Recognized formulas need only original dimensions at layout time.
        // An inferred equation without LaTeX still composites its original pixels.
        let mut original_image = image.clone();
        original_image.formula_image = true;
        let original = if self.deferred_images && formula.is_some() {
            raster_cache::prepare(
                source,
                &original_image,
                self.raster_target,
                self.raster_generation,
            )?
        } else {
            raster_cache::load(
                source,
                &original_image,
                self.raster_target,
                self.raster_generation,
            )?
        };
        if let (Some(authored), Some(recognized)) =
            (number, formula.and_then(|f| f.equation_number.as_deref()))
        {
            let normalize = |s: &str| {
                s.chars()
                    .filter(|c| !c.is_whitespace() && !matches!(c, '(' | ')' | '（' | '）'))
                    .collect::<String>()
            };
            if normalize(authored) != normalize(recognized) {
                return Ok(false);
            }
        }
        let em = (style.typography.font_size * 1.12).max(style.typography.minimum_font_size);
        let pad_x = (em * 0.4).max(6.0).min((width - 1.0).max(0.0) * 0.25);
        let page_height = (paginator.bottom - paginator.top).max(1.0);
        let pad_y = (em * 0.25)
            .max(4.0)
            .min((page_height - 1.0).max(0.0) * 0.25);
        let inner_width = (width - pad_x * 2.0).max(1.0);
        let number = number.or(formula.and_then(|f| f.equation_number.as_deref()));
        let number_image = number.and_then(|number| {
            let label = if number.starts_with(['(', '（']) {
                number.to_owned()
            } else {
                format!("({number})")
            };
            formula_raster::prepare(
                &MathRun {
                    original: None,
                    source: rebook_publication::MathSource::from_latex(format!(r"\text{{{label}}}")),
                    display: false,
                    size_scale: 0.85,
                },
                &style.typography,
                style.foreground,
                inner_width,
                self.formula_fonts(),
                self.deferred_images
                    .then_some((source, self.raster_generation)),
            )
            .map(formula_raster::PreparedFormula::into_tuple)
            .ok()
        });
        // A number must never disappear when its renderer rejects the label.
        if number.is_some() && number_image.is_none() {
            return Ok(false);
        }
        let number_gap = 12.0;
        let stacked = number_image
            .as_ref()
            .is_some_and(|(_, w, _)| inner_width - 2.0 * (w + number_gap) < em * 2.0);
        let usable = if stacked {
            inner_width
        } else {
            number_image.as_ref().map_or(inner_width, |(_, w, _)| {
                (inner_width - 2.0 * (w + number_gap)).max(1.0)
            })
        };
        let rendered = if let Some(formula) = formula {
            formula_raster::prepare(
                &MathRun {
                    original: None,
                    source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
                    display: true,
                    size_scale: 1.0,
                },
                &style.typography,
                style.foreground,
                usable,
                self.formula_fonts(),
                self.deferred_images
                    .then_some((source, self.raster_generation)),
            )
            .map(formula_raster::PreparedFormula::into_tuple)
        } else {
            let prepared = prepare_inline_raster(
                original_run.expect("checked original run"),
                original.clone(),
                &style.typography,
                usable,
                0,
                0,
            );
            Ok((prepared.image, prepared.width, prepared.height))
        };
        let Ok((raster, w, h)) = rendered else {
            return Ok(false);
        };
        let Some((raster, w, h)) = padded_display_row(
            (raster, w, h),
            number_image,
            inner_width,
            page_height,
            pad_x,
            pad_y,
            stacked,
        ) else {
            return Ok(false);
        };
        // Inline equation images are annotated on their owning paragraph;
        // standalone images use their own (possibly zero-length) source anchor.
        let notes = formula.filter(|_| self.formula_notes_visible).and_then(|f|
            owner.iter().chain(image.source.iter()).map(|origin| source.visible_formula_notes(origin, &f.latex))
                .find(|notes| !notes.is_empty())).unwrap_or_default();
        let bare = (raster, w, h);
        let (raster, w, h) = formula_notes::append(bare.clone(), &notes, width,
            &style.typography, style.foreground, &self.svg_options,
            self.deferred_images.then_some((source, self.raster_generation)))
            .unwrap_or(bare);
        let gap = style.typography.font_size * style.typesetting.media_gap_em;
        paginator.push_image(
            raster,
            ImageStyle {
                width: Some(ImageLength::Pixels(w)),
                height: Some(ImageLength::Pixels(h)),
                margin_before: gap,
                margin_after: gap,
                ..ImageStyle::default()
            },
            owner.or_else(|| image.source.clone()),
            None,
        );
        if let Some(formula) = formula
            && let Some(PageItem::Image(placed)) = paginator.items.last_mut()
        {
            placed.formula_presentation = Some(FormulaPresentation {
                original,
                source: rebook_publication::MathSource::from_latex(formula.latex.clone()),
            });
        }
        Ok(true)
    }
}
