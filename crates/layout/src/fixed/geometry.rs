use peniko::kurbo::Affine;
use rebook_publication::FixedNode;

pub(super) fn number(v: &str) -> Option<f64> {
    v.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && v.abs() <= 1e8)
}

pub(super) fn length(v: &str, extent: f64, em: f64, rem: f64) -> Option<f64> {
    let v = v.trim();
    for (suffix, unit) in [
        ("rem", rem),
        ("em", em),
        ("px", 1.),
        ("pt", 96. / 72.),
        ("pc", 16.),
        ("in", 96.),
        ("cm", 96. / 2.54),
        ("mm", 96. / 25.4),
        ("%", extent / 100.),
    ] {
        if let Some(s) = v.strip_suffix(suffix) {
            return number(s).map(|n| n * unit);
        }
    }
    number(v)
}

pub(super) fn get<'a>(node: &'a FixedNode, key: &str) -> &'a str {
    node.properties.get(key).map_or("", String::as_str)
}

// Logical values are inherited through the containing frame's direction.
// Keep these keys static: positioning is on the hot path for word-level FXL.
macro_rules! box_edges {
    ($name:ident, $prefix:literal) => {
        pub(super) fn $name(node: &FixedNode, width: f64, rem: f64, rtl: bool) -> [f64; 4] {
            let value = |k| length(get(node, k), width, node.font.size as f64, rem);
            let start = value(concat!($prefix, "-inline-start"));
            let end = value(concat!($prefix, "-inline-end"));
            let (left, right) = if rtl { (end, start) } else { (start, end) };
            [
                value(concat!($prefix, "-block-start")).or_else(|| value(concat!($prefix, "-top"))),
                right.or_else(|| value(concat!($prefix, "-right"))),
                value(concat!($prefix, "-block-end"))
                    .or_else(|| value(concat!($prefix, "-bottom"))),
                left.or_else(|| value(concat!($prefix, "-left"))),
            ]
            .map(Option::unwrap_or_default)
        }
    };
}
box_edges!(margins, "margin");
box_edges!(paddings, "padding");

pub(super) fn border_widths(node: &FixedNode) -> [f64; 4] {
    node.decoration
        .as_ref()
        .and_then(|d| d.borders)
        .unwrap_or_default()
        .map(|b| b.width as f64)
}

fn radians(v: &str) -> Option<f64> {
    use std::f64::consts::{PI, TAU};
    for (suffix, factor) in [
        ("grad", PI / 200.),
        ("deg", PI / 180.),
        ("rad", 1.),
        ("turn", TAU),
    ] {
        if let Some(n) = v.strip_suffix(suffix) {
            return number(n).map(|v| v * factor);
        }
    }
    (number(v) == Some(0.)).then_some(0.)
}

fn list(mut rest: &str, w: f64, h: f64, em: f64, rem: f64) -> Option<Affine> {
    let mut a = Affine::IDENTITY;
    while !rest.trim().is_empty() {
        let (name, tail) = rest.trim_start().split_once('(')?;
        let (args, tail) = tail.split_once(')')?;
        rest = tail;
        let v = args
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        let x = |v: &str| length(v, w, em, rem);
        let y = |v: &str| length(v, h, em, rem);
        a = a * match (name.trim(), v.as_slice()) {
            ("translate" | "translatex", [s]) => Affine::translate((x(s)?, 0.)),
            ("translatey", [s]) => Affine::translate((0., y(s)?)),
            ("translate", [s, t]) => Affine::translate((x(s)?, y(t)?)),
            ("scale", [s]) => Affine::scale(number(s)?),
            ("scalex", [s]) => Affine::scale_non_uniform(number(s)?, 1.),
            ("scaley", [s]) => Affine::scale_non_uniform(1., number(s)?),
            ("scale", [s, t]) => Affine::scale_non_uniform(number(s)?, number(t)?),
            ("rotate" | "rotatez", [s]) => Affine::rotate(radians(s)?),
            ("skew" | "skewx", [s]) => Affine::skew(radians(s)?.tan(), 0.),
            ("skewy", [s]) => Affine::skew(0., radians(s)?.tan()),
            ("skew", [s, t]) => Affine::skew(radians(s)?.tan(), radians(t)?.tan()),
            ("matrix", [a, b, c, d, e, f]) => Affine::new([
                number(a)?,
                number(b)?,
                number(c)?,
                number(d)?,
                number(e)?,
                number(f)?,
            ]),
            _ => return None,
        };
    }
    Some(a)
}

pub(super) fn transform(node: &FixedNode, w: f64, h: f64, rem: f64) -> Affine {
    let em = f64::from(node.font.size);
    let value = get(node, "transform");
    if value.is_empty() || value == "none" {
        return Affine::IDENTITY;
    }
    let Some(matrix) = list(value, w, h, em, rem) else {
        return Affine::IDENTITY;
    };
    let mut tokens = get(node, "transform-origin").split_ascii_whitespace();
    let mut x = tokens.next().unwrap_or("center");
    let mut y = tokens.next().unwrap_or("center");
    if matches!(x, "top" | "bottom") || matches!(y, "left" | "right") {
        std::mem::swap(&mut x, &mut y)
    }
    let axis = |s: &str, n: f64| match s {
        "left" | "top" => 0.,
        "right" | "bottom" => n,
        _ => length(s, n, em, rem).unwrap_or(n / 2.),
    };
    let (x, y) = (axis(x, w), axis(y, h));
    Affine::translate((x, y)) * matrix * Affine::translate((-x, -y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peniko::kurbo::Point;
    #[test]
    fn css_functions_post_multiply_and_keep_mirrors() {
        let m = list(
            "translate(50%, 2px) rotate(90deg) scale(0.05,-1)",
            100.,
            80.,
            16.,
            16.,
        )
        .unwrap();
        let p = m * Point::new(20., 4.);
        assert!(p.distance(Point::new(54., 3.)) < 1e-6);
        assert!(m.determinant() < 0.);
        assert_eq!(list("scale(0)", 1., 1., 1., 1.).unwrap().determinant(), 0.);
        assert!(list("translate(0) garbage()", 1., 1., 1., 1.).is_none());
    }
}
