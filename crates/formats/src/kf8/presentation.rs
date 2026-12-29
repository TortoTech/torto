//! Kindle EXTH presentation metadata and a conservative fallback for converted
//! comics whose KF8 spine preserved the page viewports but lost fixed-layout.
use super::{ExthEntry, Header, optional_u32, parse_exth, usize_at_u32};
use crate::fixed::CanvasOptions;
use crate::source::{SectionContent, SourceSection};

#[derive(Default)]
pub(crate) struct Presentation {
    fixed: Option<bool>,
    comic: bool,
    size: Option<[u32; 2]>,
    progression_rtl: Option<bool>,
    writing_rtl: Option<bool>,
}

impl Presentation {
    pub(super) fn read(&mut self, entry: &ExthEntry<'_>) {
        if !matches!(entry.kind, 122 | 123 | 126 | 525 | 527) || entry.data.len() > 128 {
            return;
        }
        let Ok(value) = std::str::from_utf8(entry.data) else {
            return;
        };
        let value = value.trim_matches(['\0', ' ']).trim().to_ascii_lowercase();
        match (entry.kind, value.as_str()) {
            (122, "true" | "1") => self.fixed = Some(true),
            (122, "false" | "0") => self.fixed = Some(false),
            (123, kind) => self.comic = kind == "comic",
            (126, resolution) => {
                if let Some((w, h)) = resolution.split_once('x')
                    && let (Some(w), Some(h)) = (dimension(w), dimension(h))
                {
                    self.size = Some([w, h]);
                }
            }
            (525, "horizontal-rl" | "vertical-rl") => self.writing_rtl = Some(true),
            (525, "horizontal-lr" | "vertical-lr") => self.writing_rtl = Some(false),
            (527, "rtl") => self.progression_rtl = Some(true),
            (527, "ltr") => self.progression_rtl = Some(false),
            _ => {}
        }
    }

    // A dual MOBI can carry the layout declaration only in its second header.
    // Ignore broken optional metadata rather than losing the primary rendition.
    pub(super) fn overlay_kf8(&mut self, record: &[u8]) {
        if !Header::parse(record).is_ok_and(|header| header.version >= 8)
            || optional_u32(record, 128).unwrap_or(0) & 0x40 == 0
        {
            return;
        }
        if let Ok(len) = usize_at_u32(record, 20)
            && let Some(start) = 16usize.checked_add(len)
            && let Ok(entries) = parse_exth(record, start)
        {
            for entry in &entries {
                self.read(entry);
            }
        }
    }

    pub(crate) fn canvas_options(&self, sections: &[SourceSection]) -> Option<CanvasOptions> {
        let inferred = match self.fixed {
            Some(false) => return None,
            Some(true) => false,
            None if self.comic && self.size.is_some() => false,
            None => {
                if sections.len() < 2 || !sections.iter().all(full_page_image) {
                    return None;
                }
                true
            }
        };
        Some(CanvasOptions {
            rtl: self.progression_rtl.or(self.writing_rtl).unwrap_or(false),
            size: self.size,
            // Converters can add reader margins even when each image already
            // fills its viewport. Preserve authored margins on declared pages.
            ignore_body_margins: inferred,
        })
    }
}

fn dimension(s: &str) -> Option<u32> {
    s.trim().parse().ok().filter(|n| (1..=100_000).contains(n))
}

// Check only small, already reconstructed documents. Never load CSS or decode
// images at import, and never infer a whole book from its cover or first page.
fn full_page_image(section: &SourceSection) -> bool {
    let SectionContent::Html(html) = &section.content else {
        return false;
    };
    if html.len() > 64 * 1024 || !html.contains("viewport") {
        return false;
    }
    let Ok(doc) = roxmltree::Document::parse(html) else {
        return false;
    };
    let [Some(w), Some(h)] = rebook_html::fixed_viewport(&doc) else {
        return false;
    };
    let (Some(w), Some(h)) = (dimension(&w), dimension(&h)) else {
        return false;
    };
    let Some(body) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("body"))
    else {
        return false;
    };
    let mut found = false;
    for node in body.descendants() {
        if node.is_text() && !node.text().unwrap_or_default().trim().is_empty() {
            return false;
        }
        if !node.is_element() {
            continue;
        }
        match node.tag_name().name() {
            "body" | "section" | "div" | "p" | "span" | "figure" => {}
            "img"
                if !found
                    && node.attribute("src").is_some_and(|s| !s.trim().is_empty())
                    && node.attribute("width").and_then(dimension) == Some(w)
                    && node.attribute("height").and_then(dimension) == Some(h) =>
            {
                found = true
            }
            _ => return false,
        }
    }
    found
}
