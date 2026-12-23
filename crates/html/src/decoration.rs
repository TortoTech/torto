//! Parse only supported visual properties; the normal indexed cascade still owns
//! specificity, source order, inline declarations and !important.
use super::*;
use cssparser::{Parser, ParserInput, Token};
use rebook_publication::{
    AuthoredBox, BackgroundLayer, BackgroundSize, Border, BoxEdge, InlinePaint, LineStyle,
    RubyAlign,
};
type Props = HashMap<String, String>;
const EDGES: [&str; 4] = ["top", "right", "bottom", "left"];

/// Delimiters inside strings and functions (notably a data URL) are not
/// declaration or layer boundaries.
pub(super) fn split(s: &str, separator: char) -> Vec<&str> {
    if !s.contains(['(', '"', '\'', '\\']) {
        return s.split(separator).collect();
    }
    let mut input = ParserInput::new(s);
    let mut p = Parser::new(&mut input);
    let mut start = 0;
    let mut result = vec![];
    while let Ok(token) = p.next_including_whitespace_and_comments() {
        if matches!(
            (separator, token),
            (';', Token::Semicolon) | (',', Token::Comma)
        ) {
            let end = p.position().byte_index();
            result.push(&s[start..end - 1]);
            start = end;
        }
    }
    result.push(&s[start..]);
    result
}

fn tokens(s: &str) -> Vec<&str> {
    let mut i = ParserInput::new(s);
    let mut p = Parser::new(&mut i);
    let mut parts = vec![];
    while !p.is_exhausted() {
        p.skip_whitespace();
        let start = p.position();
        let Ok(token) = p.next() else { break };
        if matches!(token, Token::Function(_) | Token::ParenthesisBlock) {
            let _: Result<(), cssparser::ParseError<'_, ()>> = p.parse_nested_block(|inner| {
                while inner.next().is_ok() {}
                Ok(())
            });
        }
        parts.push(p.slice_from(start).trim());
    }
    parts
}
pub(super) fn url(s: &str) -> Option<String> {
    let mut i = ParserInput::new(s);
    let mut p = Parser::new(&mut i);
    let url = p.expect_url().ok()?;
    p.expect_exhausted().ok()?;
    Some(url.to_string())
}

fn line(value: &str) -> Option<LineStyle> {
    Some(match value {
        "none" => LineStyle::None,
        "hidden" => LineStyle::Hidden,
        "solid" => LineStyle::Solid,
        "dotted" => LineStyle::Dotted,
        "dashed" => LineStyle::Dashed,
        "double" => LineStyle::Double,
        _ => return None,
    })
}
fn width(value: &str) -> Option<f32> {
    Some(match value {
        "thin" => 1.,
        "medium" => 3.,
        "thick" => 5.,
        _ => css_length(value)
            .filter(|w| w.is_finite() && *w >= 0.)?
            .min(128.),
    })
}
fn border_decl(p: &mut Props, key: &str, v: &str) {
    let parts = tokens(v);
    if let Some(suffix @ ("width" | "style" | "color")) = key.strip_prefix("border-") {
        if parts.is_empty() || parts.len() > 4 || parts.iter().any(|v| !valid_side(suffix, v)) {
            return;
        }
        let sides = match parts.as_slice() {
            [a] => [*a; 4],
            [a, b] => [*a, *b, *a, *b],
            [a, b, c] => [*a, *b, *c, *b],
            [a, b, c, d] => [*a, *b, *c, *d],
            _ => return,
        };
        for (edge, value) in EDGES.iter().zip(sides) {
            p.insert(format!("border-{edge}-{suffix}"), value.into());
        }
        return;
    }
    let side = key.strip_prefix("border-");
    if let Some((edge, sub)) = side.and_then(|s| s.split_once('-')) {
        if EDGES.contains(&edge) && valid_side(sub, v) {
            p.insert(key.into(), v.into());
        }
        return;
    }
    let mut w = None;
    let mut l = None;
    let mut c = None;
    if parts.is_empty() {
        return;
    }
    for part in parts {
        if line(part).is_some() && l.is_none() {
            l = Some(part)
        } else if width(part).is_some() && w.is_none() {
            w = Some(part)
        } else if valid_side("color", part) && c.is_none() {
            c = Some(part)
        } else {
            return;
        }
    }
    for edge in EDGES {
        if side.is_some_and(|s| s != edge) {
            continue;
        }
        for (name, value) in [
            ("style", l.unwrap_or("none")),
            ("color", c.unwrap_or("currentcolor")),
            ("width", w.unwrap_or("medium")),
        ] {
            p.insert(format!("border-{edge}-{name}"), value.into());
        }
    }
    // The semantic box recognizers also inspect authored shorthand.
    p.insert(key.into(), v.into());
}
fn valid_side(sub: &str, v: &str) -> bool {
    match sub {
        "style" => line(v).is_some(),
        "width" => width(v).is_some(),
        "color" => v == "currentcolor" || css_color(v).is_some(),
        _ => false,
    }
}
fn bg_shorthand(p: &mut Props, v: &str) {
    let mut images = vec![];
    let mut repeats = vec![];
    let mut positions = vec![];
    let mut sizes = vec![];
    let mut origins = vec![];
    let mut clips = vec![];
    let mut color = "transparent".to_string();
    let all = split(v, ',');
    if all.len() > 16 {
        return;
    }
    for (idx, part) in all.iter().enumerate() {
        if part.trim().is_empty() {
            return;
        }
        let mut image = "none";
        let mut repeat = vec![];
        let mut pos = vec![];
        let mut size = vec![];
        let mut boxes = vec![];
        let mut after = false;
        for raw in tokens(part) {
            let val = raw.to_ascii_lowercase();
            match val.as_str() {
                "none" => image = "none",
                "repeat" | "no-repeat" | "repeat-x" | "repeat-y" => repeat.push(val),
                "border-box" | "padding-box" | "content-box" => boxes.push(val),
                "scroll" => (),
                "/" if !pos.is_empty() => after = true,
                _ if url(raw).is_some() => image = raw,
                _ if valid_side("color", &val) && idx + 1 == all.len() => color = val,
                "cover" | "contain" | "auto" if after => size.push(val),
                "center" | "top" | "right" | "bottom" | "left" => pos.push(val),
                _ if length(&val).is_some() => {
                    if after {
                        size.push(val)
                    } else {
                        pos.push(val)
                    }
                }
                _ => return,
            }
        }
        if after && size.is_empty() {
            return;
        }
        images.push(image);
        repeats.push(if repeat.is_empty() {
            "repeat".into()
        } else {
            repeat.join(" ")
        });
        positions.push(if pos.is_empty() {
            "0% 0%".into()
        } else {
            pos.join(" ")
        });
        sizes.push(if size.is_empty() {
            "auto".into()
        } else {
            size.join(" ")
        });
        origins.push(
            boxes
                .first()
                .cloned()
                .unwrap_or_else(|| "padding-box".into()),
        );
        clips.push(boxes.last().cloned().unwrap_or_else(|| "border-box".into()));
    }
    for (name, v) in [
        ("image", images.join(",")),
        ("repeat", repeats.join(",")),
        ("position", positions.join(",")),
        ("size", sizes.join(",")),
        ("origin", origins.join(",")),
        ("clip", clips.join(",")),
        ("color", color),
    ] {
        p.insert(format!("background-{name}"), v);
    }
    p.insert("background".into(), v.into());
}

pub(super) fn insert(p: &mut Props, name: &str, v: &str) -> bool {
    if name == "border"
        || name.strip_prefix("border-").is_some_and(|s| {
            matches!(s, "style" | "width" | "color")
                || EDGES.contains(&s.split('-').next().unwrap_or(""))
        })
    {
        border_decl(p, name, v);
        true
    } else if name == "background" {
        bg_shorthand(p, v);
        true
    } else if name == "background-color" {
        !valid_side("color", v)
    } else if name == "background-image" {
        split(v, ',')
            .iter()
            .any(|s| s.trim() != "none" && url(s).is_none())
    } else if name == "letter-spacing" {
        !matches!(v, "normal" | "inherit" | "unset" | "initial") && spacing(v, 1., 1.).is_none()
    } else {
        false
    }
}

fn length(v: &str) -> Option<ImageLength> {
    let (px, frac) = css_horizontal_length(v)?;
    Some(if v.ends_with('%') {
        ImageLength::Fraction(frac)
    } else {
        ImageLength::Pixels(px)
    })
}
fn spacing(v: &str, scale: f32, root: f32) -> Option<ImageLength> {
    let fraction = |s: &str, size: f32| {
        s.parse::<f32>()
            .ok()
            .map(|n| n * size)
            .filter(|n| n.is_finite())
            .map(ImageLength::Fraction)
    };
    if let Some(n) = v.strip_suffix("rem") {
        fraction(n, root)
    } else if let Some(n) = v.strip_suffix("em") {
        fraction(n, scale)
    } else if v.ends_with("px") || v.ends_with("pt") || v.parse::<f32>() == Ok(0.) {
        css_length(v)
            .filter(|n| n.is_finite())
            .map(ImageLength::Pixels)
    } else {
        None
    }
}
fn color(p: &Props) -> Option<Rgba> {
    let value = p.get("background-color")?;
    if value == "currentcolor" {
        Some(
            p.get("color")
                .and_then(|s| css_color(s))
                .unwrap_or(Rgba::BLACK),
        )
    } else {
        css_color(value)
    }
}
pub(super) fn borders(p: &Props) -> Option<[Border; 4]> {
    if !p
        .keys()
        .any(|k| k.starts_with("border-") && k.ends_with("-style"))
    {
        return None;
    }
    Some(EDGES.map(|side| {
        let get = |name: &str| p.get(&format!("border-{side}-{name}")).map(String::as_str);
        let style = get("style").and_then(line).unwrap_or_default();
        let width = if matches!(style, LineStyle::None | LineStyle::Hidden) {
            0.
        } else {
            get("width").and_then(width).unwrap_or(3.)
        };
        Border {
            style,
            width,
            color: get("color")
                .and_then(css_color)
                .or_else(|| p.get("color").and_then(|s| css_color(s))),
        }
    }))
}

pub(super) fn text(style: &mut TextStyle, p: &Props, root: f32, inline: bool) {
    if let Some(v) = p.get("letter-spacing") {
        match v.as_str() {
            "normal" | "initial" => style.tracking = None,
            _ => {
                if let Some(s) = spacing(v, style.size_scale, root) {
                    style.tracking = Some(s)
                }
            }
        }
    }
    if let Some(v) = p.get("ruby-align") {
        style.ruby_align = match v.as_str() {
            "start" => RubyAlign::Start,
            "center" => RubyAlign::Center,
            "space-between" => RubyAlign::Between,
            _ => RubyAlign::Around,
        }
    }
    if inline && (p.contains_key("background-color") || p.keys().any(|k| k.starts_with("border-")))
    {
        let mut paint = style.paint.unwrap_or_default();
        if let Some(c) = color(p) {
            paint.fill = Some(c)
        }
        if let Some(edges) = borders(p) {
            paint.border = edges
                .iter()
                .copied()
                .find(|b| b.width > 0.0)
                .unwrap_or_default();
            paint.sides =
                edges.iter().enumerate().fold(
                    0,
                    |mask, (i, b)| {
                        if b.width > 0.0 { mask | 1 << i } else { mask }
                    },
                );
        }
        if paint != InlinePaint::default() {
            style.paint = Some(paint)
        }
    }
}

fn edge(s: &str) -> BoxEdge {
    match s {
        "padding-box" => BoxEdge::Padding,
        "content-box" => BoxEdge::Content,
        _ => BoxEdge::Border,
    }
}
fn position(s: &str) -> [ImageLength; 2] {
    let mut words = s.split_whitespace();
    let mut x = words.next().unwrap_or("0%");
    let mut y = words.next().unwrap_or("center");
    if matches!(x, "top" | "bottom") || matches!(y, "left" | "right") {
        std::mem::swap(&mut x, &mut y)
    }
    [x, y].map(|s| match s {
        "center" => ImageLength::Fraction(0.5),
        "right" | "bottom" => ImageLength::Fraction(1.),
        _ => length(s).unwrap_or(ImageLength::Pixels(0.)),
    })
}
impl StyleSheet {
    fn layers(&self, p: &Props) -> Vec<BackgroundLayer> {
        let Some(images) = p.get("background-image") else {
            return vec![];
        };
        let base = p
            .get("background-image-base")
            .and_then(|s| PublicationUrl::parse(s).ok())
            .or_else(|| self.document.clone());
        let Some(base) = base else { return vec![] };
        split(images, ',')
            .into_iter()
            .take(16)
            .enumerate()
            .filter_map(|(i, s)| {
                let href = self.image_url(&base, &url(s)?)?;
                let get = |name, default| {
                    p.get(name)
                        .and_then(|v| v.split(',').map(str::trim).cycle().nth(i))
                        .unwrap_or(default)
                };
                let size = match get("background-size", "auto") {
                    "contain" => BackgroundSize::Contain,
                    "cover" => BackgroundSize::Cover,
                    s => {
                        let mut w = s.split_whitespace();
                        BackgroundSize::Explicit([
                            w.next().and_then(length),
                            w.next().and_then(length),
                        ])
                    }
                };
                let repeat = match get("background-repeat", "repeat") {
                    "no-repeat" | "no-repeat no-repeat" => [false, false],
                    "repeat-x" | "repeat no-repeat" => [true, false],
                    "repeat-y" | "no-repeat repeat" => [false, true],
                    _ => [true, true],
                };
                Some(BackgroundLayer {
                    href,
                    size,
                    repeat,
                    position: position(get("background-position", "0% 0%")),
                    origin: edge(get("background-origin", "padding-box")),
                    clip: edge(get("background-clip", "border-box")),
                })
            })
            .collect()
    }

    pub(super) fn visual_box(
        &self,
        n: Node<'_, '_>,
        p: &Props,
    ) -> Option<std::sync::Arc<AuthoredBox>> {
        if let Some(value) = self.box_cache.borrow().get(&n.id()) {
            return value.clone();
        }
        let value = self.compute_box(n, p);
        self.box_cache.borrow_mut().insert(n.id(), value.clone());
        value
    }
    fn compute_box(&self, n: Node<'_, '_>, p: &Props) -> Option<std::sync::Arc<AuthoredBox>> {
        let fill = color(p);
        let borders = borders(p);
        let layers = self.layers(p);
        if fill.is_none()
            && borders.is_none()
            && layers.is_empty()
            && !p.get("border-collapse").is_some_and(|v| v == "collapse")
        {
            return None;
        }
        let padding = EDGES.map(|s| {
            p.get(&format!("padding-{s}"))
                .and_then(|v| css_length(v))
                .unwrap_or_default()
                .clamp(0., 256.)
        });
        Some(std::sync::Arc::new(AuthoredBox {
            fill,
            borders,
            layers,
            padding,
            parent: None,
            height: p
                .get("height")
                .and_then(|v| css_length(v))
                .unwrap_or_default()
                .clamp(0., 4096.),
            group: n.id().get() + 1,
            canvas: matches!(n.tag_name().name(), "html" | "body"),
            collapse: p.get("border-collapse").is_some_and(|v| v == "collapse"),
            clone_edges: p.get("box-decoration-break").is_some_and(|v| v == "clone"),
        }))
    }
}
