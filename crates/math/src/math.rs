use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock, Mutex};

use fontique::{Blob, Collection, CollectionOptions, FallbackKey};
use mathrax::{DiagnosticLevel, DisplayStyle, FontFace, Formula, MathInput, RenderOptions};
use rebook_publication::MathSource;
use unicode_script::UnicodeScript;

const PARSE_BUDGET: usize = 1024 * 1024;
const PARSE_ENTRIES: usize = 128;
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_LENGTH: f32 = 8192.0;
const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Syntax {
    Latex,
    MathMl,
}

type Parsed = Result<Arc<Formula>, String>;

#[derive(Default)]
struct ParseCache {
    entries: VecDeque<(Syntax, String, Parsed)>,
    charge: usize,
}

fn parse(syntax: Syntax, source: &str) -> Parsed {
    static CACHE: LazyLock<Mutex<ParseCache>> = LazyLock::new(Mutex::default);
    if source.len() > MAX_SOURCE_BYTES {
        return Err("Formula source exceeds the size limit".into());
    }
    let lookup = |cache: &mut ParseCache| {
        let i = cache
            .entries
            .iter()
            .position(|(kind, text, _)| *kind == syntax && text == source)?;
        let entry = cache.entries.remove(i)?;
        let parsed = entry.2.clone();
        cache.entries.push_back(entry);
        Some(parsed)
    };
    if let Some(parsed) = lookup(&mut CACHE.lock().unwrap_or_else(|e| e.into_inner())) {
        return parsed;
    }
    let parsed = mathrax::parse(match syntax {
        Syntax::Latex => MathInput::Latex(source),
        Syntax::MathMl => MathInput::MathMl(source),
    })
    .map(Arc::new)
    .map_err(|e| e.to_string());
    // Charge for the source, AST overhead, and diagnostic strings. MathRax's
    // parsed AST is opaque and does not expose the size of its allocations.
    let cost = |text: &str| text.len() * 24 + 128;
    let charge = cost(source);
    if charge <= PARSE_BUDGET {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = lookup(&mut cache) {
            return cached;
        }
        while cache.charge + charge > PARSE_BUDGET || cache.entries.len() >= PARSE_ENTRIES {
            let Some((_, old, _)) = cache.entries.pop_front() else {
                break;
            };
            cache.charge -= cost(&old);
        }
        cache.charge += charge;
        cache
            .entries
            .push_back((syntax, source.into(), parsed.clone()));
    }
    parsed
}

/// Formula geometry in logical pixels. The baseline is at y=0.
#[derive(Debug)]
pub struct MathResult {
    pub advance: f32,
    pub width: f32,
    pub left: f32,
    pub ascent: f32,
    pub descent: f32,
    pub svg_fragment: String,
}

impl MathResult {
    /// Wrap a baseline-oriented fragment without shifting its glyph positions.
    pub fn svg(&self, padding: f32) -> String {
        let width = (self.width + 2.0 * padding).max(1.0);
        let height = (self.ascent + self.descent + 2.0 * padding).max(1.0);
        let x = self.left - padding;
        let y = -self.ascent - padding;
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {width} {height}" width="{width}" height="{height}">{}</svg>"#,
            self.svg_fragment,
        )
    }
}

/// A named face from the current reader's font snapshot.
#[derive(Clone)]
pub struct TextFont {
    pub family: String,
    pub data: Blob<u8>,
    pub index: u32,
}

pub fn render_math(
    latex: &str,
    font_size: f32,
    text_color: &str,
    display: bool,
) -> Result<MathResult, String> {
    render(
        Syntax::Latex,
        latex,
        font_size,
        text_color,
        display,
        &[],
        None,
    )
}

pub fn render_source(
    source: &MathSource,
    font_size: f32,
    text_color: &str,
    display: bool,
    active: &[&TextFont],
    language: Option<&str>,
) -> Result<MathResult, String> {
    match source {
        MathSource::Latex { latex } => render(
            Syntax::Latex,
            latex,
            font_size,
            text_color,
            display,
            active,
            language,
        ),
        MathSource::PresentationMathMl {
            mathml,
            tex_annotation,
            ..
        } => render(
            Syntax::MathMl,
            mathml,
            font_size,
            text_color,
            display,
            active,
            language,
        )
        .or_else(|native_error| {
            if let Some(tex) = tex_annotation {
                render(
                    Syntax::Latex,
                    tex,
                    font_size,
                    text_color,
                    display,
                    active,
                    language,
                )
            } else {
                Err(native_error)
            }
        }),
    }
}

fn render(
    syntax: Syntax,
    source: &str,
    font_size: f32,
    text_color: &str,
    display: bool,
    active: &[&TextFont],
    language: Option<&str>,
) -> Result<MathResult, String> {
    if !font_size.is_finite() || !(1.0..=MAX_LENGTH).contains(&font_size) {
        return Err("Invalid formula font size".into());
    }
    let formula = parse(syntax, source)?;
    let primary = primary()?;
    let options = RenderOptions {
        font_size,
        color: Some(text_color.into()),
        display_style: if display {
            DisplayStyle::Display
        } else {
            DisplayStyle::Inline
        },
    };
    let mut fallbacks: Vec<_> = active
        .iter()
        .filter_map(|font| FontFace::from_text_slice(font.data.as_ref(), font.index).ok())
        .collect();
    let mut refs: Vec<_> = fallbacks.iter().collect();
    let mut list = mathrax::layout_with_fallbacks(&formula, primary, &refs, &options)
        .map_err(|e| e.to_string())?;
    let system = system_fonts(
        list.diagnostics
            .iter()
            .filter_map(|d| missing_char(&d.message)),
        language,
    );
    if !system.is_empty() {
        fallbacks.extend(
            system
                .iter()
                .filter_map(|(data, index)| FontFace::from_text_slice(data.as_ref(), *index).ok()),
        );
        refs = fallbacks.iter().collect();
        list = mathrax::layout_with_fallbacks(&formula, primary, &refs, &options)
            .map_err(|e| e.to_string())?;
    }
    let mut unsupported = list
        .diagnostics
        .iter()
        .filter(|d| d.level == DiagnosticLevel::Unsupported);
    if let Some(first) = unsupported.next() {
        let mut error = first.message.clone();
        for diagnostic in unsupported.take(7) {
            let _ = write!(error, "; {}", diagnostic.message);
        }
        return Err(error);
    }
    let metrics = list.metrics;
    let ink = list.ink_bounds;
    let left = ink.min_x.min(0.0);
    let width = ink.max_x.max(metrics.advance_width) - left;
    let ascent = metrics.ascent.max(-ink.min_y);
    let descent = metrics.descent.max(ink.max_y);
    if [metrics.advance_width, width, ascent, descent]
        .into_iter()
        .any(|v| !v.is_finite() || !(0.0..=MAX_LENGTH).contains(&v))
        || ascent + descent > MAX_LENGTH
    {
        return Err("Formula layout exceeds the geometry limit".into());
    }
    let fonts: Vec<_> = std::iter::once(primary).chain(refs).collect();
    let svg_fragment = mathrax::to_svg_fragment_with_fonts(&list, &fonts);
    if svg_fragment.len() > MAX_SVG_BYTES || (svg_fragment.is_empty() && !list.items.is_empty()) {
        return Err("Formula SVG exceeds the size limit or contains no outlines".into());
    }
    if width == 0.0 && svg_fragment.is_empty() {
        return Err("Formula has no visible content or spacing".into());
    }
    Ok(MathResult {
        advance: metrics.advance_width,
        width,
        left,
        ascent,
        descent,
        svg_fragment,
    })
}

fn primary() -> Result<&'static FontFace<'static>, String> {
    static PRIMARY: LazyLock<Result<FontFace<'static>, mathrax::Error>> =
        LazyLock::new(FontFace::default_math);
    PRIMARY.as_ref().map_err(ToString::to_string)
}

fn missing_char(message: &str) -> Option<char> {
    let (hex, _) = message
        .strip_prefix("missing glyph for U+")?
        .split_once(' ')?;
    char::from_u32(u32::from_str_radix(hex, 16).ok()?)
}

fn system_fonts(chars: impl Iterator<Item = char>, language: Option<&str>) -> Vec<(Blob<u8>, u32)> {
    static SYSTEM: LazyLock<Mutex<Collection>> = LazyLock::new(|| {
        Mutex::new(Collection::new(CollectionOptions {
            system_fonts: true,
            ..Default::default()
        }))
    });
    let mut scripts = Vec::new();
    let mut missing = Vec::new();
    for ch in chars.take(128) {
        let tag = ch.script().short_name();
        if !scripts.contains(&tag) {
            scripts.push(tag);
        }
        if !missing.contains(&ch) {
            missing.push(ch);
        }
    }
    if missing.is_empty() {
        return Vec::new();
    }
    let infos = {
        let mut collection = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
        let mut infos = Vec::new();
        for tag in scripts {
            let ids: Vec<_> = collection
                .fallback_families(FallbackKey::from((
                    tag.parse::<fontique::Script>()
                        .unwrap_or(fontique::Script::UNKNOWN),
                    language.unwrap_or("und"),
                )))
                .take(6)
                .collect();
            for id in ids {
                if let Some(info) = collection
                    .family(id)
                    .and_then(|family| family.default_font().cloned())
                    && !infos.iter().any(|previous: &fontique::FontInfo| {
                        previous.source().id == info.source().id && previous.index() == info.index()
                    })
                {
                    infos.push(info);
                }
            }
        }
        infos
    };
    let mut fonts = Vec::new();
    for info in infos {
        let Some(data) = info.load(None) else {
            continue;
        };
        let Ok(face) = FontFace::from_text_slice(data.as_ref(), info.index()) else {
            continue;
        };
        let before = missing.len();
        missing.retain(|ch| face.glyph_index(*ch).is_none());
        if missing.len() < before {
            fonts.push((data, info.index()));
        }
        if missing.is_empty() {
            break;
        }
    }
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: &str = "<math><mi>x</mi></math>";

    fn mathml(mathml: &str, tex: Option<&str>) -> MathSource {
        MathSource::PresentationMathMl {
            mathml: mathml.into(),
            tex_annotation: tex.map(str::to_owned),
            fallback: Some("spoken math".into()),
        }
    }

    #[test]
    fn tex_and_mathml_keep_baseline_geometry_and_emit_paths() {
        let fraction = render_math(r"\frac{1}{2}", 24.0, "#dddddd", true).unwrap();
        assert!(fraction.advance > 0.0);
        assert!(fraction.ascent > 0.0 && fraction.descent > 0.0);
        assert!(fraction.svg_fragment.contains("<rect"));
        assert!(fraction.svg_fragment.contains("#dddddd"));
        assert!(!fraction.svg_fragment.contains("<text"));
        let native = render_source(
            &mathml("<math><mfrac><mi>x</mi><mi>y</mi></mfrac></math>", None),
            24.0,
            "#dddddd",
            true,
            &[],
            None,
        )
        .unwrap();
        assert!(native.svg_fragment.contains("<rect"));
        assert!(native.ascent > 0.0 && native.descent > 0.0);
    }

    #[test]
    fn native_math_wins_and_unsupported_math_tries_tex_annotation() {
        let native =
            |markup, tex| render_source(&mathml(markup, tex), 16.0, "#000", false, &[], None);
        assert_eq!(
            native(X, Some("y")).unwrap().svg_fragment,
            native(X, None).unwrap().svg_fragment
        );
        let expected = render_math(r"x^2", 16.0, "#000", false).unwrap();
        assert_eq!(
            native("<math><mfrac><mi>x</mi></mfrac></math>", Some("x^2"))
                .unwrap()
                .svg_fragment,
            expected.svg_fragment,
        );
        assert!(native("<math><apply><ci>x</ci></apply></math>", None).is_err());
        assert!(
            native(
                "<math><semantics><annotation>x^2</annotation></semantics></math>",
                Some("x^2")
            )
            .is_ok()
        );
    }

    #[test]
    fn active_text_font_supplies_chinese_in_both_syntaxes() {
        let font = TextFont {
            family: "LXGW WenKai GB Screen".into(),
            data: Blob::new(Arc::new(include_bytes!(
                "../../../assets/fonts/LXGWWenKaiGBScreen.ttf"
            ))),
            index: 0,
        };
        let tex = MathSource::from_latex(r"\text{中文}".into());
        let xml = mathml("<math><mtext>中文</mtext></math>", None);
        for source in [tex, xml] {
            let result =
                render_source(&source, 16.0, "#333", false, &[&font], Some("zh-CN")).unwrap();
            assert!(result.svg_fragment.matches("<path").count() >= 2);
            assert!(!result.svg_fragment.contains("<text"));
        }
    }

    #[test]
    fn supported_paddleocr_formulas_keep_geometry() {
        for latex in [
            r"^{2}",
            r"C^{^{\prime}}",
            r"\begin{array}{rl}a&=b\\c&=d\end{array}",
            r"\begin{aligned}a&=b\\c&=d\end{aligned}",
            r"\mathcal{V}\leftrightarrow V",
            r"\sum\limits_{\substack{x>0\\y>0}}x",
            r"\frac{a}{b}\Bigg|c",
            r"\varepsilon_{_{0}}",
            r"\Pr(A)\quad\mathring{A}\quad x^{\prime}",
            r"1\AA\hspace{1em}\vert x\vert",
            r"\begin{array}{r}a\\\hline b\end{array}",
            r"\uwave{x}",
            r"\theta\sim\frac{\overbrace{Gm/rc}^{v\downarrow}}{c}",
        ] {
            let result = render_math(latex, 16.0, "#262624", true)
                .unwrap_or_else(|error| panic!("{latex}: {error}"));
            assert!(!result.svg_fragment.is_empty(), "{latex}");
        }
    }

    #[test]
    fn unsupported_tex_never_returns_partial_math() {
        for (latex, expected) in [
            (r"\definitelyunsupportedcmd{x}", r"\definitelyunsupportedcmd"),
            (r"\frac{", "unclosed"),
            (r"\frac{a}", "expected"),
            (
                r"\theta\sim\frac{\overbrace{Gm/rc}^{v\downarrow}}_{c}",
                "expected",
            ),
        ] {
            let error = render_math(latex, 16.0, "#262624", true).unwrap_err();
            assert!(
                error.to_lowercase().contains(&expected.to_lowercase()),
                "{latex}: {error}"
            );
        }
    }
}
