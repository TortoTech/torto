//! Resolve fixed-page presentation once, without loading any image resources.
use super::*;
use rebook_publication::{FIXED_EPUB_CENTER, FIXED_EPUB_PAIR, FIXED_EPUB_RTL, FIXED_EPUB_SECOND};

pub(super) fn bitmap(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/jpg" | "image/png" | "image/gif" | "image/webp" | "image/bmp"
    )
}

pub(super) fn apply_legacy_options(archive: &EpubArchive, model: &mut PackageModel) {
    let url = PublicationUrl::parse("META-INF/com.apple.ibooks.display-options.xml").unwrap();
    let Ok(xml) = archive.read_xml(&url) else {
        return;
    };
    let Ok(doc) = Document::parse(&xml) else {
        return;
    };
    for platform in doc
        .descendants()
        .filter(|n| n.has_tag_name("platform") && n.attribute("name") == Some("*"))
    {
        for option in platform.children().filter(|n| n.has_tag_name("option")) {
            let Some(value) = option.text().and_then(|v| v.trim().parse::<bool>().ok()) else {
                continue;
            };
            match option.attribute("name") {
                Some("fixed-layout") if !model.explicit_layout && value => {
                    model.metadata.layout = RenditionLayout::PrePaginated
                }
                Some("open-to-spread") if model.spread.is_none() => {
                    model.open_to_spread = Some(value)
                }
                _ => {}
            }
        }
    }
}

// Assign only consecutive, compatible pages to a spread. A forced side can
// leave an empty slot, e.g. the left-hand cover of a right-to-left manga.
pub(super) fn annotate(items: &mut [SpineItem], package: &PackageModel, rtl: bool) {
    let mut pending: Option<usize> = None;
    let mut first = true;
    for i in 0..items.len() {
        let page = &mut items[i];
        let fixed = page
            .properties
            .iter()
            .find_map(|v| match v.as_str() {
                "rendition:layout-pre-paginated" => Some(true),
                "rendition:layout-reflowable" => Some(false),
                _ => None,
            })
            .unwrap_or(package.metadata.layout == RenditionLayout::PrePaginated);
        if fixed || bitmap(&page.media_type) {
            page.properties
                .push(rebook_publication::FIXED_EPUB_PROPERTY.into());
        }
        if !page.linear {
            continue;
        }
        let cover = std::mem::take(&mut first);
        if !page.is_fixed_epub() {
            pending = None;
            continue;
        }
        if rtl {
            page.properties.push(FIXED_EPUB_RTL.into());
        }
        let spread = page
            .properties
            .iter()
            .find_map(|v| v.strip_prefix("rendition:spread-"))
            .or(package.spread.as_deref());
        if spread == Some("none") || page.fixed_property("rendition:page-spread-center") {
            page.properties.push(FIXED_EPUB_CENTER.into());
            pending = None;
            continue;
        }
        let right = page.properties.iter().find_map(|p| match p.as_str() {
            "page-spread-right" | "rendition:page-spread-right" => Some(true),
            "page-spread-left" | "rendition:page-spread-left" => Some(false),
            _ => None,
        });
        if right == Some(rtl) {
            pending = Some(i);
        } else if let Some(first) = pending.take() {
            page.properties.push(FIXED_EPUB_SECOND.into());
            items[first].properties.push(FIXED_EPUB_PAIR.into());
        } else if right.is_none() {
            if cover && package.open_to_spread == Some(false) {
                page.properties.push(FIXED_EPUB_CENTER.into());
            } else {
                pending = Some(i);
            }
        }
    }
}
