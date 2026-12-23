//! Authored EPUB canvas. Resources remain URLs until layout or painting.
use super::*;
use std::collections::HashMap;

pub const FIXED_EPUB_PROPERTY: &str = "torto:epub-fixed";

impl SpineItem {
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
