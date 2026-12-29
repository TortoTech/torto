//! Resolve fixed-page presentation once, without loading any image resources.
use super::*;
use crate::fixed::{self, Placement};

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

pub(super) fn annotate(items: &mut [SpineItem], package: &PackageModel, rtl: bool) {
    fixed::annotate(items, rtl, |page, first| {
        let fixed = page
            .properties
            .iter()
            .find_map(|v| match v.as_str() {
                "rendition:layout-pre-paginated" => Some(true),
                "rendition:layout-reflowable" => Some(false),
                _ => None,
            })
            .unwrap_or(package.metadata.layout == RenditionLayout::PrePaginated);
        if !fixed && !bitmap(&page.media_type) {
            return None;
        }
        let spread = page
            .properties
            .iter()
            .find_map(|v| v.strip_prefix("rendition:spread-"))
            .or(package.spread.as_deref());
        if spread == Some("none") || page.fixed_property("rendition:page-spread-center") {
            return Some(Placement::Center);
        }
        let side = page.properties.iter().find_map(|p| match p.as_str() {
            "page-spread-right" | "rendition:page-spread-right" => Some(Placement::Right),
            "page-spread-left" | "rendition:page-spread-left" => Some(Placement::Left),
            _ => None,
        });
        Some(
            side.unwrap_or(if first && package.open_to_spread == Some(false) {
                Placement::Center
            } else {
                Placement::Auto
            }),
        )
    });
}
