//! Preserve positioned boxes, including otherwise empty transform containers.
use super::*;
use rebook_publication::{FixedChild, FixedDocument, FixedFont, FixedNode};

use rebook_publication::{FixedOffset, FixedParagraph};

#[derive(Default)]
pub(super) struct Mapping {
    paragraphs: Vec<FixedParagraph>,
    nodes: HashMap<roxmltree::NodeId, usize>,
    cursors: Vec<usize>,
    flows: HashMap<roxmltree::NodeId, Vec<Block>>,
}

impl Mapping {
    // Reuse the semantic parser's actual runs (including source locations).
    // Only a single formatting context belongs here. A positioned descendant,
    // even a single letter, must keep its own containing block and z-order.
    pub(super) fn capture(&mut self, node: Node<'_, '_>, blocks: &[Block], sheet: &StyleSheet) {
        let tag = node.tag_name().name();
        let structured = matches!(tag, "table" | "ol" | "ul" | "dl" | "pre" | "math");
        if blocks.is_empty() {
            return;
        }
        // Keep successive paragraphs with their float so the shared breaker
        // can wrap across the paragraph boundary and obey clear:left/right.
        let floats = blocks
            .iter()
            .any(|b| matches!(b, Block::Image(i) if i.style.float_right.is_some()));
        if !structured
            && node.children().filter(Node::is_element).any(|c| {
                let name = c.tag_name().name();
                is_block_boundary(name) && name != "img" && !(floats && name == "p")
            })
        {
            return;
        }
        let mut rich = structured || floats;
        let mut has_text = false;
        for block in blocks {
            match block {
                Block::Table(_) if tag == "table" => has_text = true,
                Block::Text(t) => {
                    rich |= t.style.indent != 0. || t.style.align == TextAlignment::Justify;
                    for inline in &t.content {
                        match inline {
                            Inline::Text(run) => {
                                has_text |= !run.text.trim().is_empty();
                                rich |= run.style.drop_cap.is_some()
                                    || run.style.underline
                                    || run.style.strikethrough
                                    || run.text.contains(['\n', '\u{ad}']);
                            }
                            Inline::Ruby(_) | Inline::Math(_) => {
                                has_text = true;
                                rich = true;
                            }
                            Inline::Break | Inline::Image(_) => rich = true,
                        }
                    }
                }
                Block::LineBreak | Block::Image(_) => {}
                _ => return,
            }
        }
        if !has_text {
            return;
        }
        let own = sheet.cascaded_properties(node);
        rich |= own.contains_key("hyphens")
            || own
                .get("white-space")
                .is_some_and(|s| matches!(s.as_str(), "pre" | "pre-wrap" | "pre-line"));
        if !rich && !node.children().any(|c| c.is_element()) {
            return;
        }
        for child in node.descendants().skip(1).filter(Node::is_element) {
            let p = sheet.cascaded_properties(child);
            if matches!(
                child.tag_name().name(),
                "svg" | "video" | "object" | "canvas"
            ) || p.get("position").is_some_and(|v| v != "static")
                || p.get("transform").is_some_and(|v| v != "none")
                || p.get("visibility").is_some_and(|v| v == "hidden")
                || p.get("opacity").is_some_and(|v| v == "0")
                || p.contains_key("z-index")
                || p.contains_key("text-transform")
                || (floats
                    && child.has_tag_name("p")
                    && (p.contains_key("width") || p.contains_key("height")))
            {
                return;
            }
        }
        let mut content = blocks.to_vec();
        for block in &mut content {
            if let Block::Text(t) = block {
                // The outer fixed box already pays for its own and its
                // ancestors' margins, padding and decoration.
                t.style.margin_start = 0.;
                t.style.margin_start_fraction = 0.;
                t.style.margin_before = 0.;
                t.style.margin_after = 0.;
                t.style.decoration = None;
            }
        }
        self.flows.insert(node.id(), content);
    }

    pub(super) fn record(&mut self, collector: &InlineCollector, source: &SourceRange) {
        if collector.fixed_nodes.is_empty() {
            return;
        }
        let text: String = collector
            .content
            .iter()
            .map(|inline| match inline {
                Inline::Text(t) => t.text.clone(),
                Inline::Break => "\n".into(),
                Inline::Ruby(r) => r.base_text(),
                _ => String::new(),
            })
            .collect();
        let index = self.paragraphs.len();
        for id in &collector.fixed_nodes {
            self.nodes.insert(*id, index);
        }
        self.cursors.push(0);
        self.paragraphs.push(FixedParagraph {
            source: source.clone(),
            text: text.into(),
            translation: None,
        });
    }

    // Only advance within this collector's paragraph, in DOM order, before
    // z-order sorting. A missed node must never shift the next paragraph.
    fn offset(
        &mut self,
        id: roxmltree::NodeId,
        value: &str,
        uppercase: bool,
    ) -> Option<FixedOffset> {
        let paragraph = *self.nodes.get(&id)?;
        let cursor = &mut self.cursors[paragraph];
        let text = &self.paragraphs[paragraph].text;
        let byte = *cursor + text.get(*cursor..)?.find(value)?;
        *cursor = byte + value.len();
        Some(FixedOffset {
            uppercase,
            paragraph,
            byte,
            len: value.len(),
        })
    }
}

/// Read the numeric or device-relative viewport without constructing a canvas.
pub fn fixed_viewport(doc: &Document<'_>) -> [Option<String>; 2] {
    let mut viewport = [None, None];
    if let Some(content) = doc
        .descendants()
        .find(|n| {
            n.has_tag_name("meta")
                && n.parent_element().is_some_and(|p| p.has_tag_name("head"))
                && n.attribute("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case("viewport"))
        })
        .and_then(|n| n.attribute("content"))
    {
        let normalized = content.to_ascii_lowercase().replace(['=', ',', ';'], " ");
        let mut tokens = normalized.split_ascii_whitespace();
        while let (Some(key), Some(value)) = (tokens.next(), tokens.next()) {
            let i = match key {
                "width" => 0,
                "height" => 1,
                _ => continue,
            };
            viewport[i].get_or_insert_with(|| value.to_string());
        }
    }
    viewport
}

pub(super) fn fixed_document(
    doc: &Document<'_>,
    href: &PublicationUrl,
    sheet: &StyleSheet,
    mut mapping: Mapping,
) -> Result<FixedDocument, HtmlError> {
    let viewport = fixed_viewport(doc);
    let font = FixedFont {
        family: "serif".into(),
        resources: vec![],
        size: 16.,
        weight: 400,
        italic: false,
        tracking: 0.,
        line_height: 1.2,
        nowrap: false,
        uppercase: false,
        align: "start".into(),
    };
    let root = build(
        &mut mapping,
        sheet,
        doc.root_element(),
        href,
        &font,
        Rgba::BLACK,
        0,
    )
    .ok_or_else(|| HtmlError::InvalidDocument {
        resource: href.to_string(),
        message: "Missing fixed document root".into(),
    })?;
    Ok(FixedDocument::Xhtml {
        viewport,
        root,
        paragraphs: mapping.paragraphs,
    })
}

fn build(
    mapping: &mut Mapping,
    sheet: &StyleSheet,
    node: Node<'_, '_>,
    base: &PublicationUrl,
    parent: &FixedFont,
    ink: Rgba,
    depth: usize,
) -> Option<FixedNode> {
    let tag = node.tag_name().name().to_ascii_lowercase();
    if depth > 128
        || matches!(
            tag.as_str(),
            "head" | "style" | "script" | "noscript" | "title"
        )
        || node.attribute("hidden").is_some()
    {
        return None;
    }
    let props = sheet.cascaded_properties(node);
    let get = |k: &str| props.get(k).map(String::as_str).unwrap_or("");
    if get("display") == "none" || get("visibility") == "hidden" {
        return None;
    }
    let mut font = parent.clone();
    if let Some(family) = font_faces::primary_family(get("font-family")) {
        font.family = family
    }
    font.weight = match get("font-weight") {
        "bold" | "bolder" => 700,
        "normal" => 400,
        v => v
            .parse()
            .unwrap_or(if matches!(tag.as_str(), "strong" | "b") {
                700
            } else {
                font.weight
            }),
    };
    font.italic = match get("font-style") {
        "normal" => false,
        "italic" | "oblique" => true,
        _ => font.italic || matches!(tag.as_str(), "em" | "i"),
    };
    font.resources = sheet
        .font_faces
        .sources(&font.family, font.weight, font.italic)
        .to_vec();
    if let Some(size) = FontSize::parse(get("font-size")).and_then(|v| {
        v.resolve(
            parent.size / 16.,
            if depth == 0 {
                1.
            } else {
                sheet.root_font_size.unwrap_or(1.)
            },
        )
    }) {
        font.size = (size * 16.).clamp(0., 16384.);
    }
    if let Some(v) = get("letter-spacing")
        .strip_suffix("em")
        .and_then(|v| v.parse::<f32>().ok())
    {
        font.tracking = v * font.size;
    } else if !get("letter-spacing").is_empty() {
        font.tracking = css_length(get("letter-spacing")).unwrap_or(0.)
    }
    let lh = get("line-height");
    if !lh.is_empty() {
        font.line_height = lh
            .parse::<f32>()
            .ok()
            .or_else(|| lh.strip_suffix('%')?.parse::<f32>().ok().map(|v| v / 100.))
            .or_else(|| lh.strip_suffix("em")?.parse().ok())
            .or_else(|| css_length(lh).map(|v| v / font.size.max(0.01)))
            .unwrap_or(1.2);
    }
    if !get("white-space").is_empty() {
        font.nowrap = matches!(get("white-space"), "nowrap" | "pre")
    }
    if !get("text-transform").is_empty() {
        font.uppercase = get("text-transform") == "uppercase"
    }
    match get("text-align") {
        "" if tag == "center" => font.align = "center".into(),
        "" | "inherit" | "unset" => {}
        value => font.align = value.into(),
    }
    let color = css_color(get("color")).unwrap_or(ink);
    let image = match tag.as_str() {
        "img" => image_sources::source(node),
        "image" => attribute_local(node, "href"),
        _ => None,
    }
    .and_then(|s| sheet.image_url(base, s));
    let mut children = Vec::new();
    for child in node.children() {
        if child.is_element() {
            if let Some(element) = build(mapping, sheet, child, base, &font, color, depth + 1) {
                children.push(FixedChild::Element(Box::new(element)))
            }
        } else if let Some(s) = child.text().filter(|s| !s.trim().is_empty()) {
            let text = s
                .split(is_collapsible_html_whitespace)
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let offset = mapping.offset(child.id(), &text, font.uppercase);
            children.push(FixedChild::Text(
                if font.uppercase {
                    text.to_uppercase()
                } else {
                    text
                },
                offset,
            ));
        }
    }
    let mut properties = (*props).clone();
    if let Some(dir) = node.attribute("dir") {
        properties
            .entry("direction".into())
            .or_insert_with(|| dir.trim().to_ascii_lowercase());
    }
    for axis in ["width", "height", "viewBox"] {
        if let Some(value) = node.attribute(axis) {
            properties
                .entry(axis.into())
                .or_insert_with(|| value.into());
        }
    }
    let flow = if font.uppercase {
        Vec::new()
    } else {
        mapping.flows.remove(&node.id()).unwrap_or_default()
    };
    Some(FixedNode {
        tag,
        properties,
        font,
        color,
        decoration: sheet.visual_box(node, &props),
        flow,
        image,
        children,
    })
}
