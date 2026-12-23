//! Exercises the full EPUB -> book layout -> retained commands path.
use super::epub::{
    EpubPublication,
    tests::{minimal_entries, zip_entries},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rebook_layout::{
    LayoutEngine, LayoutViewport, PageItem, ReaderStyle, SpreadMode, TypesettingMode,
};
use rebook_publication::{BackgroundSize, Block, BookSource, ImageLength, Inline, LineStyle};
use rebook_renderer::DisplayListCompiler;
use zip::CompressionMethod::Deflated;

fn png() -> Vec<u8> {
    let mut data = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(40, 60)
        .write_to(&mut data, image::ImageFormat::Png)
        .unwrap();
    data.into_inner()
}

fn epub(body: &str, css: &str) -> EpubPublication {
    let mut entries = minimal_entries();
    let xml = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><head>
    <link rel="stylesheet" href="../Styles/Book.css"/></head><body>{body}</body></html>"#
    );
    let png = png();
    entries[5] = ("OPS/Text/chapter.xhtml", xml.as_bytes(), Deflated);
    entries.push(("OPS/Styles/Book.css", css.as_bytes(), Deflated));
    entries.push(("OPS/Images/Case.png", &png, Deflated));
    EpubPublication::open_bytes(zip_entries(&entries)).unwrap()
}

fn style() -> ReaderStyle {
    let mut style = ReaderStyle {
        spread: SpreadMode::Single,
        ..ReaderStyle::default()
    };
    style.typesetting.mode = TypesettingMode::Book;
    style.typography.font_size = 16.;
    style
}

#[test]
fn embedded_images_survive_cache_reopening_and_do_not_block_prose() {
    let data = format!("data:image/png;base64,{}", STANDARD.encode(png()));
    let xml = format!(
        r#"<img src="{data}"/><img src="data:image/png;base64,!!" alt="missing"/>
    <img src="data:image/jpeg;base64,{}"/><p>after</p>"#,
        STANDARD.encode(png())
    );
    let css = format!(
        "p{{background: url('{data}') no-repeat right center / contain; border: 2px solid tomato}}"
    );
    let source = epub(&xml, &css);
    let section = source.parse_section(0).unwrap();
    let Block::Image(img) = &section.blocks[0] else {
        panic!()
    };
    assert_eq!(
        section
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::Image(_)))
            .count(),
        1
    );
    assert!(!img.href.path().contains("base64"));
    let Block::Text(last) = section.blocks.last().unwrap() else {
        panic!()
    };
    let d = last.style.decoration.as_ref().unwrap();
    assert_eq!(d.layers[0].href, img.href);
    assert_eq!(d.borders.unwrap()[0].width, 2.);
    assert!(matches!(&last.content[0],Inline::Text(t) if t.text=="after"));
    let reopened = epub(&xml, &css);
    assert_eq!(reopened.resource(&img.href).unwrap().bytes.as_ref(), png());
}

#[test]
fn stylesheet_relative_background_preserves_case_and_is_not_clickable() {
    let source = epub(
        r#"<p>First <span>mark</span></p>"#,
        "p{background:#fc8 url('../Images/Case.png') no-repeat right center / contain; border:1px solid red; border-left:4px double black; padding:8px} span{background:rgba(20, 40, 20, .6);border-bottom: 1px dotted blue}",
    );
    let section = source.parse_section(0).unwrap();
    let Block::Text(t) = &section.blocks[0] else {
        panic!()
    };
    let d = t.style.decoration.as_ref().unwrap();
    assert_eq!(d.layers[0].href.path(), "OPS/Images/Case.png");
    assert_eq!(d.layers[0].size, BackgroundSize::Contain);
    assert_eq!(d.layers[0].repeat, [false; 2]);
    assert_eq!(d.borders.unwrap()[3].style, LineStyle::Double);
    assert_eq!(d.borders.unwrap()[0].width, 1.);
    let Inline::Text(mark) = t.content.last().unwrap() else {
        panic!()
    };
    let paint = mark.style.paint.unwrap();
    assert_eq!(paint.fill.unwrap().alpha, 153);
    assert_eq!(paint.border.style, LineStyle::Dotted);
    let mut config = style();
    for unified in [false, true] {
        if unified {
            config.typesetting.mode = TypesettingMode::Unified
        }
        let result = LayoutEngine::new()
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(600, 480).unwrap(),
                &config,
            )
            .unwrap();
        let page = &result.pages[0];
        assert_eq!(page.decorations.is_empty(), unified);
        if !unified {
            let f = &page.decorations[0];
            assert_eq!(f.layers.len(), 1);
            assert!(
                DisplayListCompiler
                    .compile(page)
                    .image_at(f.rect.x + f.rect.width - 10., f.rect.y + f.rect.height / 2.)
                    .is_none()
            );
        }
    }
}

#[test]
fn letter_spacing_changes_only_inter_character_gaps_and_rtc_uses_first_layer() {
    let source = epub(
        r#"<p>abc</p><p class="wide">a<span>b</span>c</p><p class="wide"><b>abc</b></p>
    <p><ruby><rb>湖</rb><rtc><rt>みずうみ</rt></rtc><rtc><rt>lake</rt></rtc></ruby></p>"#,
        ".wide{letter-spacing:2px}b{font-weight:normal;letter-spacing:normal}ruby{ruby-position:under}",
    );
    let sec = source.parse_section(0).unwrap();
    let Block::Text(t) = &sec.blocks[1] else {
        panic!()
    };
    assert!(
        matches!(&t.content[0],Inline::Text(r) if r.style.tracking==Some(ImageLength::Pixels(2.)))
    );
    let result = LayoutEngine::new()
        .layout_section(
            &source,
            &sec,
            LayoutViewport::new(660, 880).unwrap(),
            &style(),
        )
        .unwrap();
    let text = result.pages[0]
        .items
        .iter()
        .filter_map(|i| match i {
            PageItem::Text(t) => Some(t),
            _ => None,
        })
        .collect::<Vec<_>>();
    let w = |i: usize| text[i].layout.width();
    assert!((w(1) - w(0) - 4.).abs() < 0.1, "{} {}", w(0), w(1));
    assert!((w(2) - w(0)).abs() < 0.1);
    assert_eq!(&*text[3].text, "湖");
    assert_eq!(text[3].ruby.len(), 1);
    assert!(text[3].ruby[0].offset_y > 0.);
}

#[test]
fn leading_linked_image_and_opposing_float_wrap_ruby_then_clear() {
    let source = epub(
        r##"<p><a href="#end"><img class="left" src="../Images/Case.png"/></a><img class="right" src="../Images/Case.png"/>Beside <ruby>湖<rt>みずうみ</rt></ruby>.</p>
        <p>Below first line.</p><p id="end">After clearing.</p>"##,
        ".left{display:inline;float:inline-start;width:80px;margin-right:12px}.right{float:right;width:70px;margin-left:10px}#end{clear:both}p{margin:0}",
    );
    let sec = source.parse_section(0).unwrap();
    assert!(matches!(
        &sec.blocks[..],
        [Block::Image(_), Block::Image(_), Block::Text(_), ..]
    ));
    let mut config = style();
    config.typesetting.fit_block_images = true;
    let result = LayoutEngine::new()
        .layout_section(
            &source,
            &sec,
            LayoutViewport::new(670, 780).unwrap(),
            &config,
        )
        .unwrap();
    let page = &result.pages[0];
    let images = page
        .items
        .iter()
        .filter_map(|item| match item {
            PageItem::Image(i) => Some(i),
            _ => None,
        })
        .collect::<Vec<_>>();
    let texts = page
        .items
        .iter()
        .filter_map(|item| match item {
            PageItem::Text(t) => Some(t),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(images.len(), 2);
    assert!((images[0].y - images[1].y).abs() < 0.1);
    assert!(images[0].x < images[1].x);
    assert_eq!(texts[0].ruby.len(), 1);
    for text in &texts[..2] {
        assert!(text.layout.has_flow_exclusion());
        let line = text.layout.get(0).unwrap();
        assert!(line.metrics().inline_min_coord > 0.0);
        for item in line.items() {
            if let rebook_layout::text_layout::PositionedLayoutItem::GlyphRun(g) = item {
                let x = text.origin_x + g.offset();
                assert!(x >= images[0].x + images[0].width + 11.9, "{x}");
                assert!(x + g.advance() <= images[1].x - 9.9);
            }
        }
    }
    assert!(!texts[2].layout.has_flow_exclusion());
    assert!(texts[2].origin_y >= images[0].y + images[0].height - 0.1);
}

#[test]
fn decorated_container_is_sliced_across_pages() {
    let source = epub(
        &format!("<div>{}</div>", "<p>Short line</p>".repeat(30)),
        "div{background-color:#eee;border:1px solid blue}",
    );
    let sec = source.parse_section(0).unwrap();
    let layout = LayoutEngine::new()
        .layout_section(
            &source,
            &sec,
            LayoutViewport::new(450, 330).unwrap(),
            &style(),
        )
        .unwrap();
    assert!(layout.pages.len() > 2);
    let mut consumed = 0.;
    for page in &layout.pages {
        assert_eq!(page.decorations.len(), 1);
        let d = &page.decorations[0];
        assert!((d.before - consumed).abs() < 0.1);
        consumed += d.rect.height;
    }
    assert!((layout.pages[0].decorations[0].total - consumed).abs() < 0.1);
}
