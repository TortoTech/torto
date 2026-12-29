//! Layout in CSS pixels. The fit transform is independent of typography and DPI.
use super::*;
use peniko::kurbo::{Affine, Rect};
use rebook_publication::{FixedChild, FixedDocument, FixedFont, FixedNode};
use std::collections::HashMap;
mod fitting;
mod flow;
pub(super) use flow::FlowBox;
mod geometry;
pub(super) use fitting::fit_text;
use geometry::*;
use rebook_publication::{FixedOffset, FixedParagraph};

pub struct Canvas {
    pub original_width: f64,
    pub paragraphs: Vec<FixedParagraph>,
    pub bounds: Rect,
    pub draws: Vec<Draw>,
}

pub struct Draw {
    pub offset: Option<FixedOffset>,
    pub truncated: bool,
    pub transform: Affine,
    pub clips: Vec<(Affine, Rect)>,
    pub paint: Paint,
}
pub enum Paint {
    Flow(Box<PageLayout>),
    Decoration(Box<DecorationFragment>),
    Text(parley::Layout<TextBrush>, Rgba),
    Fill(Rect, Rgba),
    Image(RasterImage, Rect, bool),
}

#[derive(Default)]
pub(super) struct Faces {
    families: HashMap<(rebook_publication::PublicationId, PublicationUrl), Option<String>>,
    bytes: usize,
}

#[derive(Clone, Copy)]
struct Frame<'a> {
    world: Affine,
    w: f64,
    h: f64,
    definite_height: bool,
    align: &'a str,
    rtl: bool,
}

impl Frame<'_> {
    fn inline_offset(&self, gap: f64) -> f64 {
        match self.align {
            "left" => 0.,
            "center" => gap / 2.,
            "right" => gap,
            "end" if !self.rtl => gap,
            "end" => 0.,
            _ if self.rtl => gap,
            _ => 0.,
        }
    }

    // The gap excludes the border box and both non-auto margins. Normal-flow
    // inline images belong to the parent's line; block images use their own
    // auto margins. SVG <image> coordinates remain local to the outer <svg>.
    fn media_offset(&self, node: &FixedNode, gap: f64) -> f64 {
        if !matches!(node.tag.as_str(), "img" | "svg") || !matches!(get(node, "float"), "" | "none")
        {
            return 0.;
        }
        if gap < 0. {
            return if self.rtl { gap } else { 0. };
        }
        match get(node, "display") {
            "" | "inline" | "inline-block" => self.inline_offset(gap),
            "block" | "flow-root" => match (get(node, "margin-left"), get(node, "margin-right")) {
                ("auto", "auto") => gap / 2.,
                ("auto", _) => gap,
                (_, "auto") => 0.,
                _ if self.rtl => gap,
                _ => 0.,
            },
            _ => 0.,
        }
    }
}

struct Painter<'a> {
    engine: &'a mut LayoutEngine,
    source: &'a dyn BookSource,
    clips: Vec<(Affine, Rect)>,
    draws: Vec<Draw>,
    rem: f64,
    dpi: f64,
    paragraphs: Vec<FixedParagraph>,
    faces: HashMap<usize, FixedFont>,
    translations: HashMap<String, usize>,
    media_sizes: HashMap<PublicationUrl, Option<(f64, f64)>>,
    // Entries are moved into draws during the same traversal, never retained
    // across pages. Each key identifies a node in the immutable canvas tree.
    measured: HashMap<*const FixedNode, (f64, Box<PageLayout>, f64)>,
}

impl LayoutEngine {
    /// A fixed spine item is indivisible, even when its text exceeds the
    /// fragment budget of the reflowing paginator.
    pub fn layout_fixed_document(
        &mut self,
        source: &dyn BookSource,
        index: usize,
        viewport: LayoutViewport,
        style: &ReaderStyle,
    ) -> Result<Option<SectionLayout>, LayoutError> {
        if !source
            .book()
            .sections
            .get(index)
            .is_some_and(|item| item.is_fixed_canvas())
        {
            return Ok(None);
        }
        let Some(document) = source.fixed_document(index)? else {
            return Ok(None);
        };
        let (vw, vh) = (viewport.width as f64, viewport.height as f64);
        let (w, h, rem) = match &document {
            FixedDocument::Image(url) => {
                let [w, h] = source
                    .image_resource_dimensions(url)?
                    .unwrap_or([viewport.width, viewport.height]);
                (w.max(1) as f64, h.max(1) as f64, 16.)
            }
            FixedDocument::Svg(url) => {
                let [w, h] = source
                    .raster_resource_dimensions(url)?
                    .unwrap_or([viewport.width, viewport.height]);
                (w.max(1) as f64, h.max(1) as f64, 16.)
            }
            FixedDocument::Xhtml { viewport, root, .. } => {
                let body = root.children.iter().find_map(|n| match n {
                    FixedChild::Element(b) if b.tag == "body" => Some(b.as_ref()),
                    _ => None,
                });
                let dim = |i: usize, prop: &str, fallback: f64| {
                    viewport[i]
                        .as_deref()
                        .and_then(|v| {
                            if v == format!("device-{prop}") {
                                return Some(fallback);
                            }
                            number(v.trim_end_matches(|c: char| !c.is_ascii_digit() && c != '.'))
                        })
                        .filter(|n| *n > 0.)
                        .or_else(|| {
                            length(get(body.unwrap_or(root), prop), fallback, 16., 16.)
                                .filter(|v| *v > 0.)
                        })
                        .unwrap_or(fallback)
                };
                (
                    dim(0, "width", vw),
                    dim(1, "height", vh),
                    root.font.size as f64,
                )
            }
        };
        // Use the same narrow-window fallback as PDF. Only the viewing slot
        // changes: CSS viewport units and author coordinates stay page-local.
        let (_, _, visible_pages, _) = resolve_horizontal_page_geometry(vw as f32, style);
        let gap = if visible_pages == 2 {
            f64::from(style.column_gap.max(0.))
        } else {
            0.
        };
        let slot = if source.book().sections[index]
            .fixed_property(rebook_publication::FIXED_CANVAS_CENTER)
        {
            vw
        } else {
            (vw - gap) / visible_pages as f64
        };
        let scale = (slot / w).min(vh / h);
        let world = Affine::translate(((slot - w * scale) * 0.5, (vh - h * scale) * 0.5))
            * Affine::scale(scale);
        let frame = Frame {
            world,
            w,
            h,
            definite_height: true,
            align: "start",
            rtl: false,
        };
        let paper = Rect::new(0., 0., w, h);
        let bounds = world.transform_rect_bbox(paper);
        let mut painter = Painter {
            engine: self,
            source,
            clips: vec![(world, paper)],
            draws: vec![],
            rem,
            dpi: viewport.raster_scale as f64,
            paragraphs: vec![],
            faces: HashMap::new(),
            translations: HashMap::new(),
            media_sizes: HashMap::new(),
            measured: HashMap::new(),
        };
        painter.draw(
            world,
            Paint::Fill(
                paper,
                Rgba {
                    red: 255,
                    green: 255,
                    blue: 255,
                    alpha: 255,
                },
            ),
        );
        match document {
            FixedDocument::Svg(url) | FixedDocument::Image(url) => {
                painter.image(&url, world, paper, true)
            }
            FixedDocument::Xhtml {
                root, paragraphs, ..
            } => {
                for (i, p) in paragraphs.iter().enumerate() {
                    if p.translation.is_some() {
                        painter.translations.insert(p.source.start.node.clone(), i);
                    }
                }
                painter.paragraphs = paragraphs;
                painter.node(&root, frame, frame, 0.);
                painter.replace_translations();
            }
        }
        let canvas = Canvas {
            original_width: w,
            paragraphs: painter.paragraphs,
            bounds,
            draws: painter.draws,
        };
        Ok(Some(SectionLayout {
            pages: vec![PageLayout {
                viewport,
                background: style.background,
                leading_gap: 0.,
                decorations: vec![],
                items: vec![PageItem::Fixed(canvas)],
            }],
            visible_pages,
            continuation_offset_x: if visible_pages == 2 {
                (slot + gap) as f32
            } else {
                0.
            },
        }))
    }
}

impl Painter<'_> {
    fn draw(&mut self, m: Affine, paint: Paint) {
        self.draws.push(Draw {
            offset: None,
            truncated: false,
            transform: m,
            clips: self.clips.clone(),
            paint,
        })
    }

    fn family(&mut self, font: &FixedFont) -> String {
        // A private alias prevents an authored family from replacing a system
        // font or another publication's face in the same layout engine.
        let cache = &mut self.engine.fixed_faces;
        for url in &font.resources {
            let key = (self.source.book().id.clone(), url.clone());
            if let Some(alias) = cache.families.get(&key) {
                if let Some(alias) = alias {
                    return alias.clone();
                }
                continue;
            }
            if cache.families.len() >= 64 || cache.bytes >= 32 * 1024 * 1024 {
                break;
            }
            let alias = format!("TortoFixed{}", cache.families.len());
            let registered = self
                .source
                .resource(url)
                .ok()
                .filter(|r| r.bytes.len() <= 32 * 1024 * 1024 - cache.bytes)
                .and_then(|r| {
                    let bytes = r.bytes;
                    cache.bytes += bytes.len();
                    let info = parley::fontique::FontInfoOverride {
                        family_name: Some(&alias),
                        ..Default::default()
                    };
                    let faces = self
                        .engine
                        .font_context
                        .collection
                        .register_fonts(ReaderFontBlob::new(Arc::new(bytes)), Some(info));
                    (!faces.is_empty()).then_some(alias)
                });
            cache.families.insert(key, registered.clone());
            if let Some(name) = registered {
                return name;
            }
        }
        font.family.clone()
    }

    fn text(
        &mut self,
        f: &FixedFont,
        color: Rgba,
        text: &str,
        width: f64,
    ) -> parley::Layout<TextBrush> {
        let family = self.family(f);
        let mut b = self.engine.layout_context.ranged_builder(
            &mut self.engine.font_context,
            text,
            1.,
            false,
        );
        b.push_default(StyleProperty::FontFamily(FontFamily::from(family.as_str())));
        b.push_default(StyleProperty::FontSize(f.size));
        b.push_default(StyleProperty::FontWeight(FontWeight::new(f.weight as f32)));
        if f.italic {
            b.push_default(StyleProperty::FontStyle(FontStyle::Italic))
        }
        b.push_default(StyleProperty::LetterSpacing(f.tracking));
        b.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            f.line_height,
        )));
        b.push_default(StyleProperty::Brush(TextBrush::new(
            color,
            false,
            TextBaseline::Normal,
            0,
            None,
        )));
        let mut layout = b.build(text);
        layout.break_all_lines((!f.nowrap).then_some(width.max(1.) as f32));
        layout
    }

    fn dimensions(&mut self, url: &PublicationUrl) -> Option<(f64, f64)> {
        // The measurement and painting passes share just the dimensions for this page.
        *self.media_sizes.entry(url.clone()).or_insert_with(|| {
            let [w, h] = self
                .source
                .raster_resource_dimensions(url)
                .ok()
                .flatten()
                .or_else(|| self.source.image_resource_dimensions(url).ok().flatten())?;
            Some((w.max(1) as f64, h.max(1) as f64))
        })
    }

    fn image(&mut self, href: &PublicationUrl, m: Affine, rect: Rect, interactive: bool) {
        if let Some(image) = self.load_image(href, m, rect) {
            self.draw(m, Paint::Image(image, rect, interactive))
        }
    }

    fn load_image(&mut self, href: &PublicationUrl, m: Affine, rect: Rect) -> Option<RasterImage> {
        let bounds = m.transform_rect_bbox(rect);
        if rect.width() <= 0.
            || rect.height() <= 0.
            || self.clips.iter().any(|(world, r)| {
                world
                    .transform_rect_bbox(*r)
                    .intersect(bounds)
                    .is_zero_area()
            })
        {
            return None;
        }
        let block = ImageBlock {
            href: href.clone(),
            alt: String::new(),
            source: None,
            style: Default::default(),
            decoration: None,
            formula: None,
            formula_image: false,
            ocr_text: None,
            text_layer: None,
        };
        let [a, b, c, d, _, _] = m.as_coeffs();
        let target = [rect.width() * a.hypot(b), rect.height() * c.hypot(d)]
            .map(|n| (n * self.dpi).ceil().clamp(1., 8192.) as u32);
        let generation = self.engine.raster_generation;
        let result = if self.engine.deferred_images {
            raster_cache::prepare(self.source, &block, target, generation)
        } else {
            raster_cache::load(self.source, &block, target, generation)
        };
        result.ok()
    }

    fn intrinsic_size(&mut self, node: &FixedNode) -> Option<(f64, f64)> {
        if node.tag == "svg" {
            let mut values = get(node, "viewBox")
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .skip(2);
            let w = number(values.next()?)?;
            let h = number(values.next()?)?;
            return (w > 0. && h > 0.).then_some((w, h));
        }
        self.dimensions(node.image.as_ref()?)
    }

    // Resolve normal-flow children before clipping an auto-height wrapper.
    // Percentage heights against this wrapper are auto.
    fn child_height(&mut self, node: &FixedNode, width: f64, rtl: bool, depth: usize) -> f64 {
        if depth == 0 {
            return 0.;
        }
        node.children
            .iter()
            .filter_map(|child| {
                let FixedChild::Element(n) = child else {
                    return None;
                };
                if matches!(get(n, "position"), "absolute" | "fixed") {
                    return None;
                }
                let em = n.font.size as f64;
                let height = get(n, "height");
                if !height.ends_with('%')
                    && let Some(h) = length(height, 0., em, self.rem)
                {
                    return Some(h.max(0.));
                }
                let w = length(get(n, "width"), width, em, self.rem);
                if let Some((iw, ih)) = self.intrinsic_size(n) {
                    return Some(w.unwrap_or(iw) * ih / iw);
                }
                let rtl = match get(n, "direction") {
                    "rtl" => true,
                    "ltr" | "initial" => false,
                    _ => rtl,
                };
                let [mt, mr, mb, ml] = margins(n, width, self.rem, rtl);
                let [pt, pr, pb, pl] = paddings(n, width, self.rem, rtl);
                let [bt, br, bb, bl] = border_widths(n);
                let dx = pl + pr + bl + br;
                let inner = w
                    .map_or(width - ml - mr - dx, |w| {
                        if get(n, "box-sizing") == "border-box" {
                            w - dx
                        } else {
                            w
                        }
                    })
                    .max(0.);
                let key = std::ptr::from_ref(n.as_ref());
                let content = if let Some((_, _, h)) = self.measured.get(&key) {
                    *h
                } else if let Some((page, h)) = self.flow(n, inner, self.clips[0].1.height()) {
                    self.measured.insert(key, (inner, page, h));
                    h
                } else {
                    self.child_height(n, inner, rtl, depth - 1)
                };
                Some(mt + mb + pt + pb + bt + bb + content)
            })
            .sum()
    }

    fn node(&mut self, node: &FixedNode, parent: Frame<'_>, cb: Frame<'_>, flow_y: f64) -> f64 {
        let prop = |k: &str| get(node, k);
        let absolute = matches!(prop("position"), "absolute" | "fixed");
        let positioned = absolute || prop("position") == "relative";
        let transformed = !matches!(prop("transform"), "" | "none");
        let base = if absolute { cb } else { parent };
        let em = node.font.size as f64;
        let rem = self.rem;
        let len = |key: &str, extent: f64| length(prop(key), extent, em, rem);
        let x = |key: &str| len(key, base.w);
        let y = |key: &str| len(key, base.h);
        let rtl = match prop("direction") {
            "rtl" => true,
            "ltr" | "initial" => false,
            _ => parent.rtl,
        };
        let [mt, mr, mb, ml] = margins(node, base.w, rem, rtl);
        let padding @ [pt, pr, pb, pl] = paddings(node, base.w, rem, rtl);
        let [bt, br, bb, bl] = border_widths(node);
        let (dx, dy) = (pl + pr + bl + br, pt + pb + bt + bb);
        let border_box = prop("box-sizing") == "border-box";
        let (left, right, top, bottom) = (x("left"), x("right"), y("top"), y("bottom"));
        let mut width = x("width").map(|n| n - if border_box { dx } else { 0. });
        let mut height = y("height").map(|n| n - if border_box { dy } else { 0. });
        if !absolute && !base.definite_height && prop("height").ends_with('%') {
            height = None;
        }
        if (width.is_none() || height.is_none())
            && let Some((iw, ih)) = self.intrinsic_size(node)
        {
            let w = *width.get_or_insert_with(|| height.map_or(iw, |h| h * iw / ih));
            height.get_or_insert(w * ih / iw);
        }
        let available = base.w
            - ml
            - mr
            - dx
            - if absolute {
                left.unwrap_or_default() + right.unwrap_or_default()
            } else {
                0.
            };
        let shrink = absolute && width.is_none() && (left.is_none() || right.is_none());
        let mut w = width
            .unwrap_or(available)
            .min(x("max-width").unwrap_or(f64::MAX))
            .max(x("min-width").unwrap_or(0.))
            .max(0.);
        let flow = self
            .measured
            .remove(&std::ptr::from_ref(node))
            .filter(|(width, _, _)| *width == w)
            .map(|(_, page, h)| (page, h))
            .or_else(|| self.flow(node, w, base.h));
        let mut texts = Vec::new();
        if em > 0. && flow.is_none() {
            for child in &node.children {
                if let FixedChild::Text(s, offset) = child {
                    let layout = self.text(&node.font, node.color, s, w);
                    if let Some(pos) = offset
                        && self.paragraphs[pos.paragraph].translation.is_some()
                    {
                        self.faces
                            .entry(pos.paragraph)
                            .or_insert_with(|| node.font.clone());
                    }
                    if shrink {
                        w = layout.full_width() as f64;
                    }
                    texts.push((layout, *offset));
                }
            }
        }
        let text_h = texts.iter().map(|(l, _)| l.height() as f64).sum::<f64>();
        if absolute && let (Some(t), Some(b)) = (top, bottom) {
            height.get_or_insert(base.h - t - b - mt - mb - dy);
        }
        let h = height
            .unwrap_or_else(|| {
                if matches!(node.tag.as_str(), "html" | "body") {
                    base.h
                } else {
                    flow.as_ref().map_or_else(
                        || text_h + self.child_height(node, w, rtl, 16),
                        |(_, height)| *height,
                    )
                }
            })
            .min(y("max-height").unwrap_or(f64::MAX))
            .max(y("min-height").unwrap_or(0.))
            .max(0.);
        let (bw, bh) = (w + dx, h + dy);
        let (tx, ty) = if absolute {
            (
                left.map(|l| l + ml)
                    .or_else(|| right.map(|r| base.w - r - bw - mr))
                    .unwrap_or(ml),
                top.map(|t| t + mt)
                    .or_else(|| bottom.map(|b| base.h - b - bh - mb))
                    .unwrap_or(flow_y + mt),
            )
        } else {
            let tx = ml + parent.media_offset(node, available - w);
            let ty = flow_y + mt;
            if positioned {
                (
                    tx + left.unwrap_or(-right.unwrap_or_default()),
                    ty + top.unwrap_or(-bottom.unwrap_or_default()),
                )
            } else {
                (tx, ty)
            }
        };
        let world = base.world * Affine::translate((tx, ty)) * transform(node, bw, bh, rem);
        if !world.is_finite()
            || world.determinant() == 0.
            || world.as_coeffs().iter().any(|v| v.abs() > 1e10)
            || prop("opacity") == "0"
        {
            return if absolute { 0. } else { bh + mt + mb };
        }
        let outer = Rect::new(0., 0., bw, bh);
        self.decoration(node, world, outer, padding);
        let pad = Rect::new(bl, bt, bw - br, bh - bb);
        let clipped = matches!(prop("overflow"), "hidden" | "clip" | "scroll" | "auto");
        if clipped {
            self.clips.push((world, pad))
        }
        let content = Frame {
            world: world * Affine::translate((bl + pl, bt + pt)),
            w,
            h,
            definite_height: height.is_some() || matches!(node.tag.as_str(), "html" | "body"),
            align: &node.font.align,
            rtl,
        };
        let containing = if positioned || transformed {
            Frame {
                world: world * Affine::translate((bl, bt)),
                w: w + pl + pr,
                h: h + pt + pb,
                definite_height: true,
                ..content
            }
        } else {
            cb
        };
        if let Some(url) = &node.image {
            self.image(url, content.world, Rect::new(0., 0., w, h), true)
        }
        let mut cursor = 0.;
        if let Some((page, extent)) = flow {
            self.draw_flow(node, content.world, page);
            cursor = extent;
        } else {
            let mut children = node
                .children
                .iter()
                .filter_map(|c| match c {
                    FixedChild::Element(n) => Some(n.as_ref()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let z = |n: &FixedNode| get(n, "z-index").parse::<i32>().unwrap_or_default();
            children.sort_by_key(|n| z(n));
            let divider = children.partition_point(|n| z(n) < 0);
            for child in &children[..divider] {
                cursor += self.node(child, content, containing, cursor)
            }
            for (text, source) in texts {
                let offset = content.inline_offset(w - text.full_width() as f64);
                let dy = text.height() as f64;
                self.draw(
                    content.world * Affine::translate((offset, cursor)),
                    Paint::Text(text, node.color),
                );
                self.draws.last_mut().unwrap().offset = source;
                cursor += dy;
            }
            for child in &children[divider..] {
                cursor += self.node(child, content, containing, cursor)
            }
        }
        if clipped {
            self.clips.pop();
        }
        if absolute {
            0.
        } else {
            height.unwrap_or(cursor) + dy + mt + mb
        }
    }
}
