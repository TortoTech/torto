//! Authored EPUB canvas. Resources remain URLs until layout or painting.
use super::*;
use std::collections::HashMap;

pub const FIXED_EPUB_PROPERTY: &str = "torto:epub-fixed";

/// Pairing is computed in spine order. Visual offsets never reorder locators.
pub const FIXED_EPUB_PAIR: &str = "torto:epub-pair";
pub const FIXED_EPUB_SECOND: &str = "torto:epub-second";
pub const FIXED_EPUB_RTL: &str = "torto:epub-rtl";
pub const FIXED_EPUB_CENTER: &str = "torto:epub-center";

impl SpineItem {
    pub fn fixed_property(&self, name: &str) -> bool {
        self.properties.iter().any(|p| p == name)
    }

    pub fn is_fixed_epub(&self) -> bool {
        self.properties.iter().any(|p| p == FIXED_EPUB_PROPERTY)
    }
}

impl Book {
    pub fn is_fixed_epub(&self) -> bool {
        self.sections.iter().any(SpineItem::is_fixed_epub)
            && self
                .sections
                .iter()
                .filter(|s| s.linear)
                .all(SpineItem::is_fixed_epub)
    }
}

#[derive(Clone, Debug)]
pub enum FixedDocument {
    Svg(PublicationUrl),
    Image(PublicationUrl),
    Xhtml {
        viewport: [Option<String>; 2],
        root: FixedNode,
        paragraphs: Vec<FixedParagraph>,
    },
}

#[derive(Clone, Debug)]
pub struct FixedNode {
    pub tag: String,
    pub properties: HashMap<String, String>,
    pub font: FixedFont,
    pub color: Rgba,
    pub borders: [Border; 4],
    pub background: Option<Rgba>,
    pub wallpaper: Option<PublicationUrl>,
    pub image: Option<PublicationUrl>,
    pub children: Vec<FixedChild>,
}

#[derive(Clone, Debug)]
pub enum FixedChild {
    Text(String, Option<FixedOffset>),
    Element(Box<FixedNode>),
}

#[derive(Clone, Debug)]
pub struct FixedFont {
    pub family: String,
    pub resources: Vec<PublicationUrl>,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub tracking: f32,
    pub line_height: f32,
    pub nowrap: bool,
    pub uppercase: bool,
    pub align: String,
}

/// UTF-8 offset into one normalized semantic paragraph, before CSS transforms.
#[derive(Clone, Copy, Debug)]
pub struct FixedOffset {
    pub uppercase: bool,
    pub paragraph: usize,
    pub byte: usize,
    pub len: usize,
}

#[derive(Clone, Debug)]
pub struct FixedParagraph {
    pub source: SourceRange,
    pub text: Arc<str>,
    pub translation: Option<Arc<str>>,
}
