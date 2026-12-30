use super::*;
use rebook_publication::{Block, Inline, TableOfContentsOrigin};
use std::io::Write;

const OPF: &str = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">urn:uuid:00112233-4455-6677-8899-aabbccddeeff</dc:identifier><dc:title>Primary title</dc:title><dc:language>en</dc:language></metadata><manifest><item id="body" href="body.xhtml" media-type="application/xhtml+xml"/><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/></manifest><spine toc="ncx"><itemref idref="body"/></spine></package>"#;
const BODY: &str = "<html><body><h1 id='one'>Chapter</h1><p>Readable content.</p></body></html>";
const NAV: &str = "<html xmlns:epub='http://www.idpf.org/2007/ops'><body><nav epub:type='toc'><ol><li><a href='body.xhtml#one'>EPUB 3 chapter</a></li></ol></nav></body></html>";
const NCX: &str = "<ncx><navMap><navPoint><navLabel><text>NCX chapter</text></navLabel><content src='body.xhtml#one'/></navPoint></navMap></ncx>";

fn archive(opf: &str, body: &str, nav: Option<&str>, extras: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut put = |name: &str, bytes: &[u8]| {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    };
    put("mimetype", b"application/epub+zip");
    put(
        "META-INF/container.xml",
        b"<container><rootfiles><rootfile full-path='book.opf'/></rootfiles></container>",
    );
    put("book.opf", opf.as_bytes());
    put("body.xhtml", body.as_bytes());
    if let Some(nav) = nav {
        put("nav.xhtml", nav.as_bytes());
    }
    put("toc.ncx", NCX.as_bytes());
    for (name, bytes) in extras {
        put(name, bytes);
    }
    zip.finish().unwrap().into_inner()
}
fn png() -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[test]
fn licence_alone_preserves_addressable_chapters_including_a_joined_heading() {
    let opf = OPF
        .replace("application/x-dtbncx+xml", "application/octet-stream")
        .replace(" toc=\"ncx\"", "");
    let nav = NAV.replace("EPUB 3 chapter", "THE FULL PROJECT GUTENBERG™ LICENSE");
    let body = "<html><body><p id='first'>第一回：春</p><p id='second'>上文。\n第二回：夏</p><h2 id='one'>THE FULL PROJECT GUTENBERG™ LICENSE</h2></body></html>";
    let source = EpubPublication::open_bytes(archive(&opf, body, Some(&nav), &[])).unwrap();
    let toc = &source.book().table_of_contents;
    assert_eq!(toc.len(), 3);
    assert_eq!(toc[1].label, "第二回：夏");
    assert_eq!(toc[1].href.as_ref().unwrap().fragment(), Some("second"));
    let original = EpubPublication::open_bytes(archive(&opf, body, Some(NAV), &[])).unwrap();
    assert_eq!(original.book().table_of_contents.len(), 1);
}

#[test]
fn broken_missing_and_unlinked_nav_fall_back_to_ncx_without_losing_prose() {
    for nav in [
        None,
        Some("<html><body><nav>"),
        Some(
            "<html xmlns:epub='http://www.idpf.org/2007/ops'><nav epub:type='toc'><ol><li><span>Only text</span></li></ol></nav></html>",
        ),
    ] {
        let source = EpubPublication::open_bytes(archive(OPF, BODY, nav, &[])).unwrap();
        assert_eq!(source.book().table_of_contents[0].label, "NCX chapter");
        assert_eq!(
            source.table_of_contents_origin(),
            TableOfContentsOrigin::Embedded
        );
        assert_eq!(source.parse_section(0).unwrap().blocks.len(), 2);
    }
    let valid = EpubPublication::open_bytes(archive(OPF, BODY, Some(NAV), &[])).unwrap();
    assert_eq!(valid.book().table_of_contents[0].label, "EPUB 3 chapter");
}

#[test]
fn fallback_navigation_keeps_spine_order_and_skips_nonlinear_documents() {
    let opf = OPF.replace("application/x-dtbncx+xml", "application/octet-stream").replace(" toc=\"ncx\"", "")
        .replace("</manifest>", "<item id='two' href='two.xhtml' media-type='application/xhtml+xml'/><item id='note' href='note.xhtml' media-type='application/xhtml+xml'/></manifest>")
        .replace("</spine>", "<itemref idref='note' linear='no'/><itemref idref='two'/></spine>");
    let source = EpubPublication::open_bytes(archive(
        &opf,
        BODY,
        None,
        &[
            ("two.xhtml", BODY.as_bytes()),
            ("note.xhtml", BODY.as_bytes()),
        ],
    ))
    .unwrap();
    assert_eq!(
        source.table_of_contents_origin(),
        TableOfContentsOrigin::Fallback
    );
    let paths = source
        .book()
        .table_of_contents
        .iter()
        .map(|t| t.href.as_ref().unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(paths, ["body.xhtml", "two.xhtml"]);
}

#[test]
fn fallback_chain_and_noncanonical_media_types_keep_readable_sections() {
    let opf = OPF.replace(
        "application/xhtml+xml",
        "Application/XHTML+XML; charset=utf-8",
    );
    let source = EpubPublication::open_bytes(archive(&opf, BODY, Some(NAV), &[])).unwrap();
    assert_eq!(source.parse_section(0).unwrap().blocks.len(), 2);
    let opf = OPF.replace("</manifest>", "<item id='foreign' href='foreign.bin' media-type='application/x-foreign' fallback='body'/></manifest>")
        .replace("idref=\"body\"", "idref=\"foreign\"");
    let source = EpubPublication::open_bytes(archive(&opf, BODY, Some(NAV), &[])).unwrap();
    assert_eq!(source.book.sections[0].id.as_str(), "foreign");
    assert_eq!(source.parse_section(0).unwrap().blocks.len(), 2);
    let cyclic = opf.replace("fallback='body'", "fallback='foreign'");
    assert!(EpubPublication::open_bytes(archive(&cyclic, BODY, Some(NAV), &[])).is_err());
}

#[test]
fn cover_candidates_accept_legacy_hrefs_and_literal_archive_names() {
    let image = png();
    for (name, reference) in [
        ("Images/cover.png", "Images/cover.png"),
        ("Images/cover%20literal.png", "Images/cover%2520literal.png"),
        ("Images/cover#1.png", "Images/cover%231.png"),
    ] {
        let opf = OPF.replace(
            "</metadata>",
            &format!("<meta name='cover' content='{reference}'/></metadata>"),
        );
        let opened = crate::open_bytes(
            archive(&opf, BODY, Some(NAV), &[(name, &image)]),
            "cover.epub",
        )
        .unwrap();
        assert_eq!(opened.cover_bytes(), Some(image.as_slice()), "{name}");
    }
    let opened = crate::open_bytes(
        archive(OPF, BODY, Some(NAV), &[("Images/cover.png", &image)]),
        "cover.epub",
    )
    .unwrap();
    assert_eq!(opened.cover_bytes(), Some(image.as_slice()));
    let opened = crate::open_bytes(
        archive(OPF, BODY, Some(NAV), &[("Images/chart.png", &image)]),
        "cover.epub",
    )
    .unwrap();
    assert!(
        opened.cover_bytes().is_none(),
        "an arbitrary illustration is not a cover"
    );
}

#[test]
fn broken_declared_cover_tries_the_next_candidate() {
    let image = png();
    let opf = OPF.replace("</manifest>", "<item id='broken' href='broken.png' media-type='image/png' properties='cover-image'/></manifest>");
    let opened = crate::open_bytes(
        archive(
            &opf,
            BODY,
            Some(NAV),
            &[
                ("broken.png", b"not an image"),
                ("Images/cover.png", &image),
            ],
        ),
        "cover.epub",
    )
    .unwrap();
    assert_eq!(opened.cover_bytes(), Some(image.as_slice()));
}

#[test]
fn svg_spine_and_svg_cover_are_renderable_and_cover_is_rasterized() {
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='300' height='400'><rect width='300' height='400' fill='green'/></svg>";
    let opf = OPF.replace(
        "href=\"body.xhtml\" media-type=\"application/xhtml+xml\"",
        "href='cover.svg' media-type='image/svg+xml' properties='cover-image'",
    );
    let opened = crate::open_bytes(
        archive(&opf, BODY, Some(NAV), &[("cover.svg", svg)]),
        "svg.epub",
    )
    .unwrap();
    assert!(matches!(
        opened.source().parse_section(0).unwrap().blocks.as_slice(),
        [Block::Image(_)]
    ));
    let cover = image::load_from_memory(opened.cover_bytes().unwrap()).unwrap();
    assert_eq!((cover.width(), cover.height()), (420, 600));
}

#[test]
fn svg_metadata_and_pixels_share_archive_image_resolution_and_auto_geometry() {
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><image href='photo.png' x='10' y='20' width='120' height='80'/></svg>";
    let image = png();
    let opf = OPF.replace(
        "</manifest>",
        "<item id='svg' href='cover.svg' media-type='image/svg+xml'/></manifest>",
    );
    let source = EpubPublication::open_bytes(archive(
        &opf,
        BODY,
        Some(NAV),
        &[("cover.svg", svg), ("photo.png", &image)],
    ))
    .unwrap();
    let href = PublicationUrl::parse("cover.svg").unwrap();
    let dims = source.raster_resource_dimensions(&href).unwrap().unwrap();
    let raster = source.raster_resource(&href).unwrap().unwrap();
    assert_eq!(dims, [raster.width, raster.height]);
    assert!(raster.pixels.chunks_exact(4).any(|p| p[3] != 0));
}

#[test]
fn metadata_retains_roles_details_and_the_original_primary_title() {
    let opf = OPF.replace("</metadata>", "<dc:title xmlns:dc='http://purl.org/dc/elements/1.1/' id='alt'>Alternate main</dc:title><meta property='title-type' refines='#alt'>main</meta><dc:creator xmlns:dc='http://purl.org/dc/elements/1.1/' id='a'>Author</dc:creator><dc:creator xmlns:dc='http://purl.org/dc/elements/1.1/' id='t'>Translator</dc:creator><meta refines='#a' property='role'>aut</meta><meta refines='#t' property='role'>trl</meta><dc:publisher xmlns:dc='http://purl.org/dc/elements/1.1/'>Publisher</dc:publisher><meta name='calibre:series' content='Series'/><meta name='calibre:series_index' content='2.1'/></metadata>");
    let source = EpubPublication::open_bytes(archive(&opf, BODY, Some(NAV), &[])).unwrap();
    let metadata = &source.book.metadata;
    assert_eq!(metadata.title, "Primary title");
    assert_eq!(metadata.authors, ["Author"]);
    assert_eq!(metadata.details.contributors[1].roles, ["trl"]);
    assert_eq!(metadata.details.titles[1].kind.as_deref(), Some("main"));
    assert_eq!(metadata.details.publisher.as_deref(), Some("Publisher"));
    assert_eq!(metadata.details.series_position.as_deref(), Some("2.1"));
}

#[test]
fn deobfuscated_font_is_shared_by_resource_loading_and_intrinsic_style_detection() {
    let mut font = vec![0; 106];
    font[..4].copy_from_slice(&0x00010000u32.to_be_bytes());
    font[4..6].copy_from_slice(&1u16.to_be_bytes());
    font[12..16].copy_from_slice(b"OS/2");
    font[20..24].copy_from_slice(&28u32.to_be_bytes());
    font[24..28].copy_from_slice(&78u32.to_be_bytes());
    font[32..34].copy_from_slice(&700u16.to_be_bytes());
    let id = "urn:uuid:00112233-4455-6677-8899-aabbccddeeff";
    for (algorithm, decoder) in [
        (
            "http://www.idpf.org/2008/embedding",
            crate::font_data::Decoder::idpf(id),
        ),
        (
            "http://ns.adobe.com/pdf/enc#RC",
            crate::font_data::Decoder::adobe(id).unwrap(),
        ),
    ] {
        let mut encoded = font.clone();
        decoder.apply(&mut encoded);
        let enc = format!(
            "<encryption><EncryptedData><EncryptionMethod Algorithm='{algorithm}'/><CipherData><CipherReference URI='font.ttf'/></CipherData></EncryptedData></encryption>"
        );
        let body = "<html><head><style>@font-face {font-family:Book; src:url('font.ttf')} p {font-family:Book}</style></head><body><p>Bold font.</p></body></html>";
        let source = EpubPublication::open_bytes(archive(
            OPF,
            body,
            Some(NAV),
            &[
                ("font.ttf", &encoded),
                ("META-INF/encryption.xml", enc.as_bytes()),
            ],
        ))
        .unwrap();
        assert_eq!(
            source
                .resource(&PublicationUrl::parse("font.ttf").unwrap())
                .unwrap()
                .bytes
                .as_ref(),
            font
        );
        let section = source.parse_section(0).unwrap();
        let Block::Text(text) = &section.blocks[0] else {
            panic!("text block")
        };
        assert!(
            text.content
                .iter()
                .any(|i| matches!(i, Inline::Text(r) if r.style.bold))
        );
        let warm = EpubPublication::from_reading_index(
            source.archive.source.clone(),
            source.reading_index(),
        )
        .unwrap();
        assert_eq!(
            warm.resource(&PublicationUrl::parse("font.ttf").unwrap())
                .unwrap()
                .bytes
                .as_ref(),
            font
        );
    }
}

#[test]
fn auxiliary_navigation_survives_descriptor_cache_without_becoming_chapter_toc() {
    let opf = OPF.replace(
        "<spine toc=\"ncx\">",
        "<spine toc='ncx' page-progression-direction='rtl'>",
    );
    let nav = NAV.replace("</body>", "<nav epub:type='page-list'><ol><li><a href='body.xhtml#one'>12</a></li></ol></nav><nav epub:type='landmarks'><ol><li><a epub:type='bodymatter' href='body.xhtml'>Start</a></li></ol></nav></body>");
    let source = EpubPublication::open_bytes(archive(&opf, BODY, Some(&nav), &[])).unwrap();
    assert_eq!(source.book.table_of_contents.len(), 1);
    let meta = source.navigation_metadata().unwrap();
    assert_eq!(meta.page_list[0].label, "12");
    assert_eq!(meta.landmarks[0].kinds, ["bodymatter"]);
    assert_eq!(
        meta.page_progression,
        Some(rebook_publication::TextDirection::Rtl)
    );
    let warm =
        EpubPublication::from_reading_index(source.archive.source.clone(), source.reading_index())
            .unwrap();
    assert_eq!(warm.navigation_metadata(), Some(meta));
}

#[test]
fn usable_nonspine_targets_are_retained_as_nonlinear_and_fallback_aliases_resolve() {
    let opf = OPF.replace("</manifest>", "<item id='extra' href='extra.xhtml' media-type='application/xhtml+xml'/><item id='foreign' href='foreign.bin' media-type='application/x-foreign' fallback='body'/></manifest>");
    let nav = NAV
        .replace("body.xhtml#one", "foreign.bin#one")
        .replace("</ol>", "<li><a href='extra.xhtml'>Extra</a></li></ol>");
    let source = EpubPublication::open_bytes(archive(
        &opf,
        BODY,
        Some(&nav),
        &[("extra.xhtml", BODY.as_bytes())],
    ))
    .unwrap();
    assert_eq!(source.book.sections.len(), 2);
    assert!(!source.book.sections[1].linear);
    assert_eq!(
        source.book.table_of_contents[0]
            .href
            .as_ref()
            .unwrap()
            .to_string(),
        "body.xhtml#one"
    );
    assert_eq!(source.parse_section(1).unwrap().blocks.len(), 2);
}

#[test]
fn large_image_headers_stop_before_pixel_data_and_expand_for_long_jpeg_metadata() {
    use image::ImageFormat;
    let picture = image::RgbImage::from_fn(640, 480, |x, y| {
        let n = (x + 640 * y).wrapping_mul(2654435761).to_le_bytes();
        image::Rgb([n[1], n[2], n[3]])
    });
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::WebP,
        ImageFormat::Bmp,
        ImageFormat::Gif,
    ] {
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, format).unwrap();
        let mut data = out.into_inner();
        assert!(data.len() > 4096, "{format:?}");
        let mut reader = Cursor::new(data.as_slice());
        let dimensions =
            probe_image_header(&mut reader, data.len() as u64, &mut Vec::new()).unwrap();
        assert_eq!(dimensions, Some([640, 480]), "{format:?}");
        assert_eq!(reader.position(), 4096, "{format:?}");
        assert_eq!(crate::html_context::image_dimensions(&data), dimensions);
        if format == ImageFormat::Jpeg {
            // A legal APP1 segment can push the frame size past the first chunk.
            let mut app = vec![0xff, 0xe1, 0x20, 0];
            app.resize(8194, 0);
            data.splice(2..2, app);
            let mut reader = Cursor::new(data.as_slice());
            assert_eq!(
                probe_image_header(&mut reader, data.len() as u64, &mut Vec::new()).unwrap(),
                Some([640, 480])
            );
            assert_eq!(reader.position(), 16384);
        }
    }
}

#[test]
fn image_header_probes_support_both_zip_methods_and_never_bypass_full_read_crc() {
    let href = PublicationUrl::parse("photo.png").unwrap();
    let mut bytes = png();
    bytes.extend((0..256_000_u32).map(|n| (n.wrapping_mul(2654435761) >> 23) as u8));
    for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "photo.png",
            zip::write::SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        zip.write_all(&bytes).unwrap();
        let mut archive = EpubArchive::new(
            zip.finish().unwrap().into_inner().into(),
            EpubLimits::default(),
        )
        .unwrap();
        assert_eq!(archive.read(&href).unwrap(), bytes);
        archive.entries.get_mut("photo.png").unwrap().crc32 ^= 1;
        assert_eq!(archive.image_dimensions(&href).unwrap(), Some([2, 3]));
        assert!(archive.read(&href).is_err());
    }
}

#[test]
#[ignore = "set TORTO_TEST_BOOKS to a local book directory"]
fn local_epub_header_parity() {
    let mut stats = (0_u32, 0_u32, 0_u32, 0_u64, 0_u64);
    for path in std::fs::read_dir(std::env::var_os("TORTO_TEST_BOOKS").unwrap()).unwrap() {
        let path = path.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "epub") {
            continue;
        }
        let archive =
            EpubArchive::new(Storage::open(&path).unwrap(), EpubLimits::default()).unwrap();
        stats.0 += 1;
        for name in archive.entries.keys() {
            let Some((_, ext)) = name.rsplit_once('.') else {
                continue;
            };
            if !matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp"
            ) {
                continue;
            }
            let Ok(href) = PublicationUrl::parse(name) else {
                continue;
            };
            let Ok(bytes) = archive.read(&href) else {
                continue;
            };
            assert_eq!(
                archive.image_dimensions(&href).unwrap(),
                crate::html_context::decode_dimensions(&bytes),
                "{path:?} {name}"
            );
            let mut prefix = Vec::new();
            let size = bytes.len() as u64;
            let partial = probe_image_header(&mut bytes.as_slice(), size, &mut prefix)
                .unwrap()
                .is_some();
            stats.1 += 1;
            stats.2 += u32::from(partial);
            stats.3 += size;
            stats.4 += if partial { prefix.len() as u64 } else { size };
        }
    }
    assert!(stats.1 > 0);
    println!("books, images, prefix hits, full bytes, probed bytes = {stats:?}");
}

#[test]
fn fixed_xhtml_keeps_author_space_and_applies_transform_exactly_once() {
    use rebook_layout::{LayoutEngine, LayoutViewport, PageItem, ReaderStyle, fixed::Paint};
    let opf = OPF.replace(
        "<itemref ",
        r#"<itemref properties="rendition:layout-pre-paginated" "#,
    );
    let body = r#"<html><head>
        <meta name="viewport" content="width=648,height=936,width=900"/>
        <meta name="viewport" content="width=200,height=200"/>
        <style>#frame {position:absolute;left:49px;top:20px;width:50px;height:24px;overflow:hidden}
        .large {transform-origin:0 0;-webkit-transform:scale(0.05);transform:scale(0.05)}
        span {position:absolute;left:100px;top:40px;font-size:130px}</style></head>
        <body><div id="frame"><div class="large"><p><span>label</span></p></div></div></body></html>"#;
    let source = EpubPublication::open_bytes(archive(&opf, body, None, &[])).unwrap();
    assert!(source.book().is_fixed_canvas());
    let section = source.parse_section(0).unwrap();
    let mut engine = LayoutEngine::new();
    for base in [16., 20., 24.] {
        let mut style = ReaderStyle::default();
        style.typography.font_size = base;
        let page = engine
            .layout_section(
                &source,
                &section,
                LayoutViewport::new(648, 936).unwrap(),
                &style,
            )
            .unwrap();
        assert_eq!(page.pages.len(), 1);
        let [PageItem::Fixed(c)] = page.pages[0].items.as_slice() else {
            panic!()
        };
        assert_eq!(c.bounds.width(), 648.);
        let display = rebook_renderer::DisplayListCompiler.compile(&page.pages[0]);
        assert_eq!(display.text_region_count(), 1);
        assert_eq!(display.text_region_text(0), Some("label"));
        let hit = display.hit_test_text(55., 25., true).unwrap();
        let fragment = display.selection_fragment(hit.region_index, 0..5).unwrap();
        assert_eq!(fragment.quote, "label");
        assert_eq!(fragment.range, display.content_sources()[0]);
        assert!(!display.source_rects(&[fragment.range]).is_empty());
        assert!(display.hit_test_text(100., 25., true).is_none());
        let (draw, layout) = c
            .draws
            .iter()
            .find_map(|d| {
                if let Paint::Text(t, _) = &d.paint {
                    Some((d, t))
                } else {
                    None
                }
            })
            .unwrap();
        let [a, _, _, _, x, y] = draw.transform.as_coeffs();
        let size = layout
            .lines()
            .next()
            .unwrap()
            .runs()
            .next()
            .unwrap()
            .font_size();
        assert!((a * size as f64 - 6.5).abs() < 0.01);
        assert!((x - 54.).abs() < 0.01 && (y - 22.).abs() < 0.01, "{x},{y}");
        assert_eq!(draw.clips.len(), 2);
    }
}

#[test]
fn fixed_page_slots_follow_pdf_width_threshold_without_reflow() {
    use rebook_layout::{LayoutEngine, LayoutViewport, PageItem, ReaderStyle, SpreadMode};
    let opf = OPF.replace(
        "<itemref ",
        r#"<itemref properties="rendition:layout-pre-paginated" "#,
    );
    let body = r#"<html><head><meta name="viewport" content="width=600,height=800"/></head>
        <body><p>One page</p></body></html>"#;
    let source = EpubPublication::open_bytes(archive(&opf, body, None, &[])).unwrap();
    let mut engine = LayoutEngine::new();
    for (mode, width, count, paper_width) in [
        (SpreadMode::Single, 1000, 1, 600.),
        (SpreadMode::Scroll, 1000, 1, 600.),
        (SpreadMode::Double, 1000, 2, 500.),
        (SpreadMode::Double, 640, 1, 600.),
    ] {
        let style = ReaderStyle {
            spread: mode,
            column_gap: 0.,
            ..Default::default()
        };
        let viewport = LayoutViewport::new(width, 800).unwrap();
        let page = engine
            .layout_fixed_document(&source, 0, viewport, &style)
            .unwrap()
            .unwrap();
        assert_eq!(page.visible_pages, count);
        assert_eq!(page.pages.len(), 1);
        let [PageItem::Fixed(canvas)] = page.pages[0].items.as_slice() else {
            panic!()
        };
        assert_eq!(canvas.original_width, 600.);
        assert_eq!(canvas.bounds.width(), paper_width);
        assert_eq!(
            page.continuation_offset_x,
            if count == 2 { 500. } else { 0. }
        );
    }
}

#[test]
fn fixed_package_respects_reflowable_item_override() {
    let opf = OPF
        .replace(
            "</metadata>",
            r#"<meta property="rendition:layout">pre-paginated</meta></metadata>"#,
        )
        .replace(
            "<itemref ",
            r#"<itemref properties="rendition:layout-reflowable" "#,
        );
    let source = EpubPublication::open_bytes(archive(&opf, BODY, None, &[])).unwrap();
    assert!(!source.book().is_fixed_canvas());
    assert!(source.fixed_document(0).unwrap().is_none());
}

#[test]
#[ignore = "set TORTO_FIXED_BOOK for a real fixed-layout EPUB and optional TORTO_FIXED_OUTPUT"]
fn local_fixed_canvas_pages() {
    use anyrender::ImageRenderer;
    use rebook_layout::{LayoutEngine, LayoutViewport, PageItem, ReaderStyle, fixed::Paint};
    let path = std::env::var_os("TORTO_FIXED_BOOK").unwrap();
    let opened = crate::open_file_for_reading(path, None).unwrap();
    let source = opened.source();
    let mut engine = LayoutEngine::new();
    engine.set_deferred_images(true);
    let out = std::env::var_os("TORTO_FIXED_OUTPUT").map(std::path::PathBuf::from);
    let mut totals = (0, 0, 0);
    let mut sizes = std::collections::BTreeMap::new();
    for (index, item) in source.book().sections.iter().enumerate() {
        assert!(item.is_fixed_canvas());
        let section = source.parse_section(index).unwrap();
        let layout = engine
            .layout_section(
                source.as_ref(),
                &section,
                LayoutViewport::new(648, 936).unwrap(),
                &ReaderStyle::default(),
            )
            .unwrap();
        assert_eq!(layout.pages.len(), 1);
        let [PageItem::Fixed(canvas)] = layout.pages[0].items.as_slice() else {
            panic!()
        };
        totals.0 += 1;
        for d in &canvas.draws {
            if let Paint::Text(t, _) = &d.paint {
                for line in t.lines() {
                    for run in line.runs() {
                        let [a, b, ..] = d.transform.as_coeffs();
                        *sizes
                            .entry(format!("{:.2}", a.hypot(b) * run.font_size() as f64))
                            .or_insert(0) += 1;
                        totals.1 += 1;
                    }
                }
            }
            if let Paint::Image(i, ..) = &d.paint {
                assert!(i.deferred.is_some());
                totals.2 += 1
            }
        }
        if let Some(out) = &out
            && [4, 10, 16, 26]
                .iter()
                .any(|n| item.href.path().ends_with(&format!("F-{n}.xhtml")))
        {
            let display = rebook_renderer::DisplayListCompiler.compile(&layout.pages[0]);
            let mut pixels = Vec::new();
            let mut renderer = anyrender_vello_cpu::VelloCpuImageRenderer::new(648, 936);
            renderer.render_to_vec(
                |scene| {
                    display.paint_on_worker(
                        scene,
                        kurbo::Affine::IDENTITY,
                        canvas.bounds,
                        false,
                        |r| r.load_for_paint(source.as_ref(), 48 * 1024 * 1024).unwrap(),
                    )
                },
                &mut pixels,
            );
            image::save_buffer(
                out.join(format!("{}.png", index)),
                &pixels,
                648,
                936,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }
    println!("fixed pages, text runs, images {totals:?}, effective CSS sizes {sizes:?}");
    assert!(totals.0 > 0);
}

#[test]
fn fixed_rotated_words_share_one_normalized_source() {
    use rebook_layout::{LayoutEngine, LayoutViewport, ReaderStyle};
    let opf = OPF.replace(
        "<itemref ",
        r#"<itemref properties="rendition:layout-pre-paginated" "#,
    );
    let body = r#"<html><head><meta name="viewport" content="width=400,height=400"/></head>
      <body><p style="position:absolute;left:80px;top:80px;transform:rotate(35deg);transform-origin:0 0">
      <span style="position:absolute;left:0;top:0">First </span>
      <span style="position:absolute;left:52px;top:0">word</span></p></body></html>"#;
    let source = EpubPublication::open_bytes(archive(&opf, body, None, &[])).unwrap();
    let section = source.parse_section(0).unwrap();
    let layout = LayoutEngine::new()
        .layout_section(
            &source,
            &section,
            LayoutViewport::new(400, 400).unwrap(),
            &ReaderStyle::default(),
        )
        .unwrap();
    let display = rebook_renderer::DisplayListCompiler.compile(&layout.pages[0]);
    assert_eq!(display.text_region_count(), 1);
    assert_eq!(
        display.selection_fragment(0, 0..10).unwrap().quote,
        "First word"
    );
    let first = display.selection_fragment(0, 0..1).unwrap();
    let r = first.rects[0];
    assert!(
        display
            .hit_test_text(r.center().x as f32, r.center().y as f32, true)
            .is_some()
    );
    assert!(
        display
            .hit_test_text(r.x0 as f32, r.y0 as f32, true)
            .is_none()
    );
    assert!(display.source_ranges_contain_point(
        &[first.range],
        r.center().x as f32,
        r.center().y as f32
    ));
}

#[test]
fn image_spine_uses_primary_images_and_respects_rtl_cover_and_pairs() {
    use rebook_publication::{FIXED_CANVAS_PAIR, FIXED_CANVAS_RTL, FIXED_CANVAS_SECOND, FixedDocument};
    let opf = OPF
        .replace(
            "</manifest>",
            r#"
        <item id="a" href="a.png" media-type="image/png" fallback="body"/>
        <item id="b" href="b.png" media-type="image/png" fallback="body"/>
        <item id="c" href="c.png" media-type="image/png"/></manifest>"#,
        )
        .replace(
            r#"<spine toc="ncx"><itemref idref="body"/>"#,
            r#"<spine page-progression-direction="rtl">
        <itemref idref="a" properties="page-spread-left"/>
        <itemref idref="b" properties="page-spread-right"/>
        <itemref idref="c" properties="page-spread-left"/>"#,
        );
    let image = png();
    let source = EpubPublication::open_bytes(archive(
        &opf,
        BODY,
        None,
        &[("a.png", &image), ("b.png", &image), ("c.png", &image)],
    ))
    .unwrap();
    let pages = &source.book().sections;
    assert!(source.book().is_fixed_canvas());
    // The NCX also points at body.xhtml, retained as a non-linear link target.
    assert_eq!(pages.iter().filter(|p| p.linear).count(), 3);
    assert!(!pages[0].fixed_property(FIXED_CANVAS_PAIR));
    assert!(pages[1].fixed_property(FIXED_CANVAS_PAIR));
    assert!(pages[2].fixed_property(FIXED_CANVAS_SECOND));
    for (i, name) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        assert!(pages[i].fixed_property(FIXED_CANVAS_RTL));
        assert!(
            matches!(source.fixed_document(i).unwrap(), Some(FixedDocument::Image(url)) if url.path() == *name)
        );
    }
}

#[test]
fn legacy_display_options_are_only_a_fallback() {
    let xml = br#"<display_options><platform name="*">
        <option name="fixed-layout">true</option>
        <option name="open-to-spread">false</option></platform></display_options>"#;
    let open = |opf| {
        EpubPublication::open_bytes(archive(
            opf,
            BODY,
            None,
            &[("META-INF/com.apple.ibooks.display-options.xml", xml)],
        ))
        .unwrap()
    };
    let book = open(OPF);
    assert!(book.book().is_fixed_canvas());
    assert!(book.book().sections[0].fixed_property(rebook_publication::FIXED_CANVAS_CENTER));
    let explicit = OPF.replace(
        "</metadata>",
        r#"<meta property="rendition:layout">reflowable</meta></metadata>"#,
    );
    assert!(!open(&explicit).book().is_fixed_canvas());
}

#[test]
fn fixed_comic_images_survive_auto_height_clipping_and_inset() {
    use rebook_layout::{LayoutEngine, LayoutViewport, PageItem, ReaderStyle, fixed::Paint};
    let opf = OPF.replace(
        "<itemref ",
        "<itemref properties='rendition:layout-pre-paginated' ",
    );
    let mut engine = LayoutEngine::new();
    for style in [
        "overflow:hidden",
        "position:absolute;inset:0",
        "width:100%",
        "height:0;overflow:hidden",
    ] {
        for media in [
            r#"<img style="width:100%;height:100%" src="a.png"/>"#,
            r#"<svg width="100%" height="100%" viewBox="0 0 200 300"><image width="100%" height="100%" href="a.png"/></svg>"#,
        ] {
            let body = format!(
                r#"<html><head><meta name="viewport" content="width=200,height=300"/></head><body><div style="{style}">{media}</div></body></html>"#
            );
            let source =
                EpubPublication::open_bytes(archive(&opf, &body, None, &[("a.png", &png())]))
                    .unwrap();
            let page = engine
                .layout_fixed_document(
                    &source,
                    0,
                    LayoutViewport::new(200, 300).unwrap(),
                    &ReaderStyle::default(),
                )
                .unwrap()
                .unwrap();
            let [PageItem::Fixed(canvas)] = page.pages[0].items.as_slice() else {
                panic!()
            };
            let visible = canvas
                .draws
                .iter()
                .any(|d| matches!(d.paint, Paint::Image(_, r, _) if r.height() == 300.));
            assert_eq!(visible, !style.starts_with("height:0"), "{style} {media}");
        }
    }
}

fn fixed_image_x(markup: &str) -> f64 {
    use rebook_layout::{LayoutEngine, LayoutViewport, PageItem, ReaderStyle, fixed::Paint};
    let opf = OPF.replace(
        "<itemref ",
        "<itemref properties='rendition:layout-pre-paginated' ",
    );
    let body = format!(
        r#"<html><head><meta name="viewport" content="width=200,height=300"/></head>
           <body>{markup}</body></html>"#
    );
    let source =
        EpubPublication::open_bytes(archive(&opf, &body, None, &[("a.png", &png())])).unwrap();
    let layout = LayoutEngine::new()
        .layout_fixed_document(
            &source,
            0,
            LayoutViewport::new(200, 300).unwrap(),
            &ReaderStyle::default(),
        )
        .unwrap()
        .unwrap();
    let [PageItem::Fixed(canvas)] = layout.pages[0].items.as_slice() else {
        panic!("expected a fixed canvas")
    };
    // Inspect the authored placement before clipping an oversized image to paper.
    canvas
        .draws
        .iter()
        .find_map(|draw| match draw.paint {
            Paint::Image(_, rect, true) => Some(draw.transform.transform_rect_bbox(rect).x0),
            _ => None,
        })
        .unwrap()
}

#[test]
fn fixed_pages_use_the_same_image_candidates_as_flowing_content() {
    for image in [
        r#"<img srcset="a.png 1x, missing.png 2x"/>"#,
        r#"<picture><source type="image/png" srcset="a.png 1x"/><img src="missing.png"/></picture>"#,
    ] {
        assert_eq!(fixed_image_x(image), 0.0);
    }
}

#[test]
fn fixed_inline_images_follow_the_containing_lines_alignment() {
    // A comic page with nested auto-height wrappers and a narrower image.
    let comic = r#"<div style="text-align:center"><div><img src="a.png"
        style="height:100%;margin:0 auto;text-align:left"/></div></div>"#;
    assert_eq!(fixed_image_x(comic), 99.);
    let svg = r#"<center><svg width="60" height="90">
        <image width="20" height="30" href="a.png"/></svg></center>"#;
    assert_eq!(fixed_image_x(svg), 70., "only align the outer SVG");
    for (parent, image, expected) in [
        ("left", "text-align:center;margin:0 auto", 0.),
        ("center", "margin-left:10px;margin-right:4px", 73.),
        ("center", "display:inline-block;max-width:50px", 75.),
        ("right", "margin-right:7px", 133.),
        ("center", "position:relative;left:3px", 73.),
        ("center", "position:absolute;left:12px", 12.),
        ("right", "position:fixed;right:11px", 129.),
        ("center", "width:230px", 0.),
    ] {
        let markup = format!(
            r#"<div style="text-align:{parent}"><img src="a.png" width="60" height="90" style="{image}"/></div>"#
        );
        assert_eq!(fixed_image_x(&markup), expected, "{markup}");
    }
    let rtl =
        r#"<div dir="rtl"><div style="text-align:start"><img src="a.png" width="60"/></div></div>"#;
    assert_eq!(fixed_image_x(rtl), 140.);
    assert_eq!(fixed_image_x(&rtl.replace("start", "end")), 0.);
    assert_eq!(fixed_image_x(&rtl.replace("start", "left")), 0.);
    assert_eq!(fixed_image_x(&rtl.replace("60", "230")), -30.);
}

#[test]
fn fixed_block_images_use_auto_margins_inside_the_content_box() {
    for (style, expected) in [
        ("margin:0 auto", 60.),
        ("margin-left:auto;margin-right:7px", 103.),
        ("margin-left:7px;margin-right:auto", 17.),
        ("margin:0", 10.),
        ("margin:auto;padding:0 5px", 60.),
        ("margin:auto;width:200px", 10.),
    ] {
        let markup = format!(
            r#"<div style="width:160px;padding-left:10px;text-align:right">
              <img src="a.png" width="60" height="90" style="display:block;{style}"/>
            </div>"#
        );
        assert_eq!(fixed_image_x(&markup), expected, "{style}");
    }
}

#[test]
fn shelf_metadata_reads_the_package_without_a_usable_spine() {
    let opf = OPF.replace("</metadata>", "<dc:publisher>North Press</dc:publisher><dc:date>2021-05</dc:date></metadata>")
        .replace("<itemref idref=\"body\"/>", "");
    let details = metadata_only(archive(&opf, BODY, None, &[]).into()).unwrap().details;
    assert_eq!(details.publisher.as_deref(), Some("North Press"));
    assert_eq!(details.published.as_deref(), Some("2021-05"));
}

mod fixed_flow;
