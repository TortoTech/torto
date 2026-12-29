//! Format-independent fixed canvas. Resources remain URLs until layout or painting.
use super::*;
use std::collections::HashMap;

pub const FIXED_CANVAS_PROPERTY: &str = "torto:fixed-canvas";

/// Pairing is computed in spine order. Visual offsets never reorder locators.
pub const FIXED_CANVAS_PAIR: &str = "torto:canvas-pair";
pub const FIXED_CANVAS_SECOND: &str = "torto:canvas-second";
pub const FIXED_CANVAS_RTL: &str = "torto:canvas-rtl";
pub const FIXED_CANVAS_LEFT: &str = "torto:canvas-left";
pub const FIXED_CANVAS_RIGHT: &str = "torto:canvas-right";
pub const FIXED_CANVAS_CENTER: &str = "torto:canvas-center";

impl SpineItem {
    pub fn fixed_property(&self, name: &str) -> bool {
        self.properties.iter().any(|p| p == name)
    }

    pub fn is_fixed_canvas(&self) -> bool {
        self.fixed_property(FIXED_CANVAS_PROPERTY)
    }
}

impl Book {
    pub fn is_fixed_canvas(&self) -> bool {
        let mut linear = self.sections.iter().filter(|s| s.linear);
        linear.next().is_some_and(SpineItem::is_fixed_canvas)
            && linear.all(SpineItem::is_fixed_canvas)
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
    pub decoration: Option<Arc<AuthoredBox>>,
    /// Normal-flow content inside this CSS box. The canvas retains placement,
    /// transforms, clipping and stacking. Never contains another fixed canvas.
    pub flow: Vec<Block>,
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
