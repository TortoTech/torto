use super::*;
use rebook_layout::{LayoutEngine, LayoutViewport, ReaderStyle, SpreadMode};
use rebook_publication::{BookSource, FixedDocument, PublicationError, Resource, Section};
use rebook_renderer::{DisplayListCompiler, PageDisplayList};

fn publication(html: &str) -> EpubPublication {
    let opf = OPF.replace(
        "<itemref ",
        "<itemref properties='rendition:layout-pre-paginated' ",
    );
    let body = format!(
        "<html><head><meta name='viewport' content='width=400,height=400'/></head><body>{html}</body></html>"
    );
    EpubPublication::open_bytes(archive(&opf, &body, None, &[("tile.png", &png())])).unwrap()
}

fn render(source: &dyn BookSource, size: u32) -> PageDisplayList {
    let mut engine = LayoutEngine::new();
    engine.set_deferred_images(true);
    let mut style = ReaderStyle {
        spread: SpreadMode::Single,
        ..Default::default()
    };
    style.typography.font_size = if size == 400 { 16. } else { 48. };
    let layout = engine
        .layout_fixed_document(source, 0, LayoutViewport::new(size, size).unwrap(), &style)
        .unwrap()
        .unwrap();
    assert_eq!(layout.pages.len(), 1);
    DisplayListCompiler.compile(&layout.pages[0])
}

#[test]
fn mixed_inline_positions_follow_source_and_canvas_scale() {
    let source = publication(
        r#"<p>Start</p>
       <p style="position:absolute;left:60px;top:80px;width:300px;transform:rotate(15deg);transform-origin:0 0">One <strong>two</strong> three</p>
       <p>End</p>"#,
    );
    let mut previous: Option<f64> = None;
    for size in [400, 800] {
        let page = render(&source, size);
        assert_eq!(page.text_region_count(), 3);
        assert_eq!(page.text_region_text(1), Some("One two three"));
        let first = page.selection_fragment(1, 0..1).unwrap().rects[0];
        let mid = page.selection_fragment(1, 4..5).unwrap().rects[0];
        let last = page.selection_fragment(1, 8..9).unwrap().rects[0];
        assert!(first.x0 < mid.x0 && mid.x0 < last.x0);
        assert!(first.y0 < mid.y0 && mid.y0 < last.y0);
        assert!(
            page.hit_test_text(first.x0 as f32, first.y0 as f32, true)
                .is_none()
        );
        let hit = page
            .hit_test_text(mid.center().x as f32, mid.center().y as f32, true)
            .unwrap();
        assert_eq!(hit.region_index, 1);
        assert_eq!(page.selection_fragment(1, 4..7).unwrap().quote, "two");
        if let Some(x) = previous {
            assert!((mid.x0 - 2.0_f64 * x).abs() < 0.01);
        }
        previous = Some(mid.x0);
    }
}

#[test]
fn ruby_pre_breaks_and_list_markers_preserve_source_text() {
    let page = render(
        &publication(
            "<p><ruby>東京<rt>とうきょう</rt></ruby>駅</p><pre>one\n    two</pre><p>First<br/><br/>Last</p><ol><li>Alpha</li><li>Beta</li></ol>",
        ),
        400,
    );
    let regions = (0..page.text_region_count())
        .map(|i| page.text_region_text(i).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        regions,
        ["東京駅", "one\n    two", "First\n\nLast", "Alpha", "Beta"]
    );
    assert_eq!(page.selection_fragment(0, 0..6).unwrap().quote, "東京");
    assert_eq!(
        page.selection_fragment(3, 0..5)
            .unwrap()
            .range
            .start
            .text_offset,
        0
    );
    let first = page.selection_fragment(2, 0..1).unwrap().rects[0];
    let last = page.selection_fragment(2, 7..8).unwrap().rects[0];
    assert!(last.y0 - first.y0 > first.height() * 1.5);
}

#[test]
fn logical_spacing_and_tiled_background_share_canvas_coordinates() {
    let src = publication(
        r#"<p style="margin-inline-start:60px;padding-inline-start:20px; background-image:url(tile.png);background-size:40px 10px;background-repeat:repeat-x">Book</p>"#,
    );
    let page = render(&src, 800);
    let first = page.selection_fragment(0, 0..1).unwrap().rects[0];
    assert!((first.x0 - 160.).abs() < 0.01, "{first:?}");
    assert_eq!(page.deferred_rasters().count(), 9);
    let bounds = page.image_bounds().unwrap();
    assert_eq!((bounds.x0, bounds.x1), (120., 800.));
    assert_eq!(bounds.height(), 20.);
}

#[test]
fn positioned_overflow_clips_only_hidden_lines() {
    let page = render(
        &publication(
            "<p style='position:absolute;left:40px;top:80px;width:240px;height:23px;overflow:hidden'>A <b>word</b><br/><br/>hidden</p>",
        ),
        400,
    );
    let part = page.selection_fragment(0, 2..6).unwrap();
    assert_eq!(part.quote, "word");
    assert!(
        part.rects
            .iter()
            .all(|r| r.x0 >= 40. && r.y0 >= 80. && r.y1 <= 103.)
    );
    assert!(page.hit_test_text(41., 132., true).is_none());
}

// Mimic the fixed-document overlay without requesting a translation service.
struct Translated(EpubPublication);
impl BookSource for Translated {
    fn book(&self) -> &rebook_publication::Book {
        self.0.book()
    }
    fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
        self.0.parse_section(index)
    }
    fn resource(
        &self,
        href: &rebook_publication::PublicationUrl,
    ) -> Result<Resource, PublicationError> {
        self.0.resource(href)
    }
    fn fixed_document(&self, index: usize) -> Result<Option<FixedDocument>, PublicationError> {
        let mut doc = self.0.fixed_document(index)?;
        if let Some(FixedDocument::Xhtml { paragraphs, .. }) = &mut doc {
            let city = paragraphs
                .iter_mut()
                .find(|p| p.text.as_ref() == "Osaka")
                .unwrap();
            city.translation = Some("translated city ".repeat(30).into());
        }
        Ok(doc)
    }
}

#[test]
fn table_cells_and_translation_do_not_move_the_next_column() {
    let src = Translated(publication(
        "<table><tr><th>City</th><th>Trains</th></tr><tr><td>Osaka</td><td>12</td></tr></table>",
    ));
    let before = render(&src.0, 400);
    let after = render(&src, 400);
    assert_eq!(before.text_region_count(), 4);
    assert_eq!(after.text_region_count(), 4);
    let label = before.selection_fragment(2, 0..5).unwrap();
    let number = before.selection_fragment(3, 0..2).unwrap();
    assert!(label.rects[0].x1 < number.rects[0].x0);
    assert_eq!(
        number.rects,
        after.selection_fragment(3, 0..2).unwrap().rects
    );
    let translated = after.selection_fragment(2, 0..1).unwrap();
    assert_eq!(label.range, translated.range);
    let at = translated.rects[0].center();
    assert_eq!(
        after.overflow_translation_at(at.x as f32, at.y as f32),
        Some("translated city ".repeat(30).as_str())
    );
}

#[test]
fn floating_image_wraps_adjacent_paragraphs_until_clear() {
    let src = publication(
        r#"<style>p+p+p{clear:both}</style><div style="overflow:hidden"><img src="tile.png" style="float:left;width:80px;height:100px"/><p>Short</p><p>Wrap</p><p>Clear</p></div>"#,
    );
    let page = render(&src, 400);
    let first = page.selection_fragment(0, 0..1).unwrap().rects[0];
    let second = page.selection_fragment(1, 0..1).unwrap().rects[0];
    let last = page.selection_fragment(2, 0..1).unwrap().rects[0];
    assert!(
        first.x0 >= 80. && second.x0 >= 80. && second.y0 < 100.,
        "{first:?} {second:?}"
    );
    assert!(last.x0 < 1. && last.y0 >= 100., "{last:?}");
}

#[test]
fn auto_height_wrapper_keeps_rich_text_and_transformed_image_hits() {
    let src = publication(
        r#"<div style="overflow:hidden"><p>Visible <b>text</b></p></div><img src="tile.png" style="width:40px;height:40px;position:absolute;top:80px;left:120px"/>"#,
    );
    let page = render(&src, 800);
    assert_eq!(page.text_region_text(0), Some("Visible text"));
    assert!(page.image_at(271., 190.).is_some());
    assert!(page.image_at(15., 15.).is_none());
}

#[test]
fn scaled_mixed_text_keeps_the_authored_size_and_nowrap() {
    let src = publication(
        r#"<p style="position:absolute;top:20px;left:30px;width:110px;font-size:100px;line-height:1;white-space:nowrap;transform-origin:0 0;transform:scale(0.2)">Large <em>word</em></p>"#,
    );
    let page = render(&src, 400);
    let first = page.selection_fragment(0, 0..1).unwrap().rects[0];
    let last = page.selection_fragment(0, 9..10).unwrap().rects[0];
    assert!(first.height() >= 19.9, "{first:?}");
    assert!(
        (first.y0 - last.y0).abs() < 0.01 && last.x0 > first.x1,
        "{first:?} {last:?}"
    );
}
