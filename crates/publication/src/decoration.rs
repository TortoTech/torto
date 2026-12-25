//! Authored CSS geometry. Edges are in top, right, bottom, left order.
use super::*;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineStyle {
    #[default]
    None,
    Dotted,
    Dashed,
    Solid,
    Double,
    Hidden,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Border {
    pub width: f32,
    pub color: Option<Rgba>,
    pub style: LineStyle,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BackgroundSize {
    Contain,
    Cover,
    Explicit([Option<ImageLength>; 2]),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackgroundLayer {
    pub href: PublicationUrl,
    pub size: BackgroundSize,
    pub repeat: [bool; 2],
    pub position: [ImageLength; 2],
    pub origin: BoxEdge,
    pub clip: BoxEdge,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BoxEdge {
    Border,
    Padding,
    Content,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthoredBox {
    pub parent: Option<Arc<AuthoredBox>>,
    pub fill: Option<Rgba>,
    pub layers: Vec<BackgroundLayer>,
    pub borders: Option<[Border; 4]>,
    pub padding: [f32; 4],
    pub clone_edges: bool,
    pub height: f32,
    pub canvas: bool,
    pub group: u32,
    pub collapse: bool,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RubyAlign {
    Start,
    Center,
    Between,
    #[default]
    Around,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct InlinePaint {
    pub fill: Option<Rgba>,
    /// A compact mask for uniform inline rules, most commonly an underline.
    pub sides: u8,
    pub border: Border,
}
