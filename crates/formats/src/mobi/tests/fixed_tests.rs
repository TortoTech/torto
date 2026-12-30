use super::*;
use rebook_publication::{
    FIXED_CANVAS_PAIR, FIXED_CANVAS_RTL, FIXED_CANVAS_SECOND, FixedDocument, RenditionLayout,
};

fn publication(text: &str, extra: &[(u32, &[u8])]) -> DirectBookSource {
    open(
        &mobi6_with_metadata(text.as_bytes(), &[], extra),
        "comic.mobi",
        BookFormat::Mobi,
    )
    .unwrap()
}

const PLATE: &str = r#"<html><head><meta name="viewport" content="width=600,height=900"/>
    <style>body {margin:0 5pt; position:relative}</style></head><body><section>
    <img src="../Images/kindle-1.png" width="600" height="900"/>
    </section></body></html>"#;

fn pair(next: &str) -> String {
    format!("{PLATE}<mbp:pagebreak/>{next}")
}

#[test]
fn inferred_image_pages_ignore_converter_margins_but_respect_explicit_flow() {
    let text = pair(PLATE);
    let source = publication(&text, &[(525, b"horizontal-rl")]);
    let book = source.book();
    assert!(book.is_fixed_canvas());
    assert_eq!(book.metadata.layout, RenditionLayout::PrePaginated);
    assert!(book.sections[0].fixed_property(FIXED_CANVAS_PAIR));
    assert!(book.sections[0].fixed_property(FIXED_CANVAS_RTL));
    assert!(book.sections[1].fixed_property(FIXED_CANVAS_SECOND));
    let Some(FixedDocument::Xhtml { root, .. }) = source.fixed_document(1).unwrap() else {
        panic!()
    };
    let body = root
        .children
        .iter()
        .find_map(|child| match child {
            rebook_publication::FixedChild::Element(e) if e.tag == "body" => Some(e),
            _ => None,
        })
        .unwrap();
    assert!(!body.properties.contains_key("margin-left"));
    assert!(source.fixed_document(2).unwrap().is_none());
    let flow = publication(
        &text,
        &[(122, b"false"), (123, b"comic"), (126, b"600x900")],
    );
    assert!(!flow.book().is_fixed_canvas());
    assert!(flow.fixed_document(0).unwrap().is_none());
}

#[test]
fn an_illustration_or_device_viewport_does_not_change_prose_layout() {
    for text in [
        PLATE.to_owned(),
        pair(&PLATE.replace("</section>", "<p>chapter</p></section>")),
        pair(&PLATE.replace("width=600", "width=device-width")),
        pair(&PLATE.replace("height=900", "height=0")),
        pair(&PLATE.replace("height=\"900\"", "height=\"100\"")),
        pair(&PLATE.replace("</section>", "<img src='b.png'/></section>")),
    ] {
        let source = publication(&text, &[(528, b"true"), (126, b"invalid")]);
        assert_eq!(source.book().metadata.layout, RenditionLayout::Reflowable);
        assert!(!source.book().is_fixed_canvas());
        assert!(source.fixed_document(0).unwrap().is_none());
    }
}

#[test]
fn kindle_resolution_is_a_fallback_and_authored_text_is_selectable() {
    use rebook_layout::{LayoutEngine, LayoutViewport, ReaderStyle};
    let text = r#"<html><body><p style="position:absolute;left:25px;top:40px">Hello Kindle</p></body></html>"#;
    let source = publication(
        &format!("{text}<mbp:pagebreak/>{PLATE}"),
        &[
            (122, b"true"),
            (126, b"800X1200"),
            (525, b"horizontal-rl"),
            (527, b"ltr"),
        ],
    );
    assert!(source.book().is_fixed_canvas());
    assert!(!source.book().sections[0].fixed_property(FIXED_CANVAS_RTL));
    let size = |i| {
        let Some(FixedDocument::Xhtml { viewport, .. }) = source.fixed_document(i).unwrap() else {
            panic!()
        };
        viewport.map(Option::unwrap)
    };
    assert_eq!(size(0), ["800", "1200"]);
    assert_eq!(size(1), ["600", "900"]);
    let layout = LayoutEngine::new()
        .layout_section(
            &source,
            &source.parse_section(0).unwrap(),
            LayoutViewport::new(800, 1200).unwrap(),
            &ReaderStyle::default(),
        )
        .unwrap();
    let display = rebook_renderer::DisplayListCompiler.compile(&layout.pages[0]);
    assert_eq!(display.text_region_text(0), Some("Hello Kindle"));
    let hit = display.hit_test_text(32., 48., true).unwrap();
    assert_eq!(
        display
            .selection_fragment(hit.region_index, 0..5)
            .unwrap()
            .quote,
        "Hello"
    );
}

#[test]
fn hybrid_uses_layout_from_kf8_header() {
    let fields = exth(&[(122, b"true"), (126, b"700x1050"), (527, b"rtl")]);
    let mut header = vec![0u8; 16 + 264];
    header[16..20].copy_from_slice(b"MOBI");
    put_u32(&mut header, 20, 264);
    put_u32(&mut header, 36, 8);
    put_u32(&mut header, 128, 0x40);
    header.extend_from_slice(&fields);
    let bytes = mobi6_with_metadata(
        b"<p>text</p>",
        &[header],
        &[(122, b"false"), (121, &2u32.to_be_bytes())],
    );
    let meta = kf8::metadata(&bytes, BookFormat::Mobi).unwrap();
    let options = meta.presentation.canvas_options(&[]).unwrap();
    assert_eq!(options.size, Some([700, 1050]));
    assert!(options.rtl);
    assert!(!options.ignore_body_margins);
}

#[test]
fn kindle_fixed_text_wraps_inline_styles_in_source_order() {
    use rebook_layout::{LayoutEngine, LayoutViewport, ReaderStyle};
    let text = r#"<html><body><p style="position:absolute;left:20px;top:25px;width:340px">First <b>second</b> third<br/>Next</p></body></html>"#;
    let source = publication(text, &[(122, b"true"), (126, b"400x600")]);
    let layout = LayoutEngine::new()
        .layout_fixed_document(
            &source,
            0,
            LayoutViewport::new(400, 600).unwrap(),
            &ReaderStyle::default(),
        )
        .unwrap()
        .unwrap();
    let page = rebook_renderer::DisplayListCompiler.compile(&layout.pages[0]);
    assert_eq!(page.text_region_text(0), Some("First second third\nNext"));
    let first = page.selection_fragment(0, 0..5).unwrap().rects[0];
    let second = page.selection_fragment(0, 6..12).unwrap().rects[0];
    let third = page.selection_fragment(0, 13..18).unwrap().rects[0];
    let next = page.selection_fragment(0, 19..23).unwrap().rects[0];
    assert!(first.x1 <= second.x0 && second.x1 <= third.x0);
    assert_eq!(first.y0, third.y0);
    assert!(next.y0 > third.y0);
}
