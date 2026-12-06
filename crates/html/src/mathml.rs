//! Presentation MathML to LaTeX conversion for EPUB 3 math rendering.
//!
//! Modeled after `jgm/texmath` and `transpect/mml2tex`, targeting the LaTeX subset
//! supported by `rebook-math` (RaTeX). Unsupported MathML constructs return `None`
//! so callers can fall back to `alttext` or readable text rather than emitting
//! broken or misleading LaTeX.

use roxmltree::Node;

/// Result of extracting a `<math>` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtractedMath {
    pub latex: String,
    pub display: bool,
    pub fallback: Option<String>,
}

/// Extract LaTeX and display mode from a `<math>` element.
///
/// Priority:
/// 1. TeX `<annotation>` inside `<semantics>` (if non-empty)
/// 2. Presentation MathML subset conversion
/// 3. Returns `None` if neither succeeds (caller falls back to `alttext`/text)
pub(crate) fn extract_mathml(math_node: Node<'_, '_>) -> Option<ExtractedMath> {
    let display = is_display_mathml(math_node);
    let fallback = mathml_fallback_text(math_node);

    let element_kids = element_children(math_node);
    if element_kids.len() == 1
        && local_name(element_kids[0]).eq_ignore_ascii_case("semantics")
        && let Some(tex) = find_direct_tex_annotation(element_kids[0])
    {
        return Some(ExtractedMath {
            latex: tex,
            display,
            fallback,
        });
    }

    let latex = convert_children(math_node, None)?;
    let latex = latex.trim().to_owned();
    if latex.is_empty() {
        return None;
    }

    Some(ExtractedMath {
        latex,
        display,
        fallback,
    })
}

pub(crate) fn is_display_mathml(node: Node<'_, '_>) -> bool {
    attr(node, "display").is_some_and(|v| v.eq_ignore_ascii_case("block"))
        || attr(node, "mode").is_some_and(|v| v.eq_ignore_ascii_case("display"))
}

pub(crate) fn mathml_fallback_text(math_node: Node<'_, '_>) -> Option<String> {
    if let Some(alt) = attr(math_node, "alttext").map(str::trim)
        && !alt.is_empty()
    {
        return Some(alt.to_owned());
    }
    let mut text = String::new();
    collect_readable_text(math_node, &mut text);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn collect_readable_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    if !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str(trimmed);
                }
            }
        } else if child.is_element() {
            let tag = local_name(child);
            if matches!(tag, "annotation" | "annotation-xml") {
                continue;
            }
            collect_readable_text(child, out);
        }
    }
}

fn find_direct_tex_annotation(semantics_node: Node<'_, '_>) -> Option<String> {
    for child in semantics_node.children() {
        if !child.is_element() || !local_name(child).eq_ignore_ascii_case("annotation") {
            continue;
        }
        let Some(encoding) = attr(child, "encoding") else {
            continue;
        };
        let enc = encoding.trim().to_ascii_lowercase();
        let is_tex = enc == "application/x-tex"
            || enc == "application/x-latex"
            || enc == "text/x-tex"
            || enc == "text/x-latex"
            || enc == "tex"
            || enc == "latex";
        if !is_tex {
            continue;
        }
        let raw = collect_raw_text(child);
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn convert_children(parent: Node<'_, '_>, variant: Option<&str>) -> Option<String> {
    let mut out = String::new();
    for child in parent.children().filter(Node::is_element) {
        let part = convert_node(child, variant)?;
        push_joined(&mut out, &part);
    }
    Some(out)
}

fn convert_node(node: Node<'_, '_>, inherited_variant: Option<&str>) -> Option<String> {
    let tag = local_name(node);
    let variant = attr(node, "mathvariant").or(inherited_variant);

    match tag {
        "math" | "mrow" | "mstyle" | "mpadded" | "merror" => convert_children(node, variant),
        "semantics" => {
            if let Some(tex) = find_direct_tex_annotation(node) {
                return Some(tex);
            }
            let first = node.children().find(Node::is_element)?;
            convert_node(first, variant)
        }
        "maction" => {
            let first = node.children().find(Node::is_element)?;
            convert_node(first, variant)
        }
        "annotation" | "annotation-xml" => Some(String::new()),
        "mi" => Some(convert_mi(&collect_raw_text(node), variant)),
        "mn" => Some(convert_mn(&collect_raw_text(node), variant)),
        "mo" => Some(convert_mo(&collect_raw_text(node))),
        "mtext" => Some(convert_mtext(&collect_raw_text(node))),
        "mspace" => Some(convert_mspace(node)),
        "ms" => Some(format!(
            r"\text{{\textquotedblleft {}\textquotedblright}}",
            escape_latex_text(collect_raw_text(node).trim())
        )),
        "mfrac" => {
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let num = convert_node(children[0], variant)?;
            let den = convert_node(children[1], variant)?;
            let no_bar = attr(node, "linethickness").is_some_and(|t| {
                let t = t.trim();
                t == "0" || t == "0pt" || t == "0px" || t == "0em"
            });
            if no_bar {
                Some(format!(r"\genfrac{{}}{{}}{{0pt}}{{}}{{{num}}}{{{den}}}"))
            } else {
                Some(format!(r"\frac{{{num}}}{{{den}}}"))
            }
        }
        "msqrt" => {
            let inner = convert_children(node, variant)?;
            Some(format!(r"\sqrt{{{inner}}}"))
        }
        "mroot" => {
            // MathML <mroot> child order is (base, index); LaTeX is \sqrt[index]{base}.
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let index = convert_node(children[1], variant)?;
            Some(format!(r"\sqrt[{index}]{{{base}}}"))
        }
        "msup" => {
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let sup = convert_node(children[1], variant)?;
            Some(format!("{}^{{{sup}}}", wrap_script_base(&base)))
        }
        "msub" => {
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let sub = convert_node(children[1], variant)?;
            Some(format!("{}_{{{sub}}}", wrap_script_base(&base)))
        }
        "msubsup" => {
            let children = element_children(node);
            if children.len() != 3 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let sub = convert_node(children[1], variant)?;
            let sup = convert_node(children[2], variant)?;
            Some(format!("{}_{{{sub}}}^{{{sup}}}", wrap_script_base(&base)))
        }
        "mover" => {
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let accent_disabled =
                attr(node, "accent").is_some_and(|v| v.trim().eq_ignore_ascii_case("false"));
            let over_raw = collect_raw_text(children[1]);
            let over_trimmed = over_raw.trim();
            if !accent_disabled
                && let Some(accent) = map_over_accent(over_trimmed, is_single_symbol(&base))
            {
                return Some(format!("{accent}{{{base}}}"));
            }
            let over = convert_node(children[1], variant)?;
            if is_large_operator(&base) {
                Some(format!("{base}^{{{over}}}"))
            } else {
                Some(format!(r"\overset{{{over}}}{{{base}}}"))
            }
        }
        "munder" => {
            let children = element_children(node);
            if children.len() != 2 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let under_raw = collect_raw_text(children[1]);
            let under_trimmed = under_raw.trim();
            if let Some(accent) = map_under_accent(under_trimmed) {
                return Some(format!("{accent}{{{base}}}"));
            }
            let under = convert_node(children[1], variant)?;
            if is_large_operator(&base) {
                Some(format!("{base}_{{{under}}}"))
            } else {
                Some(format!(r"\underset{{{under}}}{{{base}}}"))
            }
        }
        "munderover" => {
            let children = element_children(node);
            if children.len() != 3 {
                return None;
            }
            let base = convert_node(children[0], variant)?;
            let under = convert_node(children[1], variant)?;
            let over = convert_node(children[2], variant)?;
            if is_large_operator(&base) {
                Some(format!("{base}_{{{under}}}^{{{over}}}"))
            } else {
                Some(format!(r"\underset{{{under}}}{{\overset{{{over}}}{{{base}}}}}"))
            }
        }
        "mfenced" => {
            let open = attr(node, "open").unwrap_or("(").trim();
            let close = attr(node, "close").unwrap_or(")").trim();
            let seps: Vec<char> = attr(node, "separators")
                .unwrap_or(",")
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let children = element_children(node);
            let mut inner = String::new();
            for (idx, child) in children.into_iter().enumerate() {
                if idx > 0 && !seps.is_empty() {
                    let sep = seps[idx.saturating_sub(1).min(seps.len() - 1)];
                    push_joined(&mut inner, &convert_mo(&sep.to_string()));
                }
                let part = convert_node(child, variant)?;
                push_joined(&mut inner, &part);
            }
            let left = map_delimiter(open);
            let right = map_delimiter(close);
            let mut out = format!(r"\left{left}");
            push_joined(&mut out, &inner);
            out.push_str(&format!(r"\right{right}"));
            Some(out)
        }
        "mtable" => {
            let rows = element_children(node);
            let mut latex_rows = Vec::with_capacity(rows.len());
            for row in rows {
                if local_name(row) != "mtr" {
                    return None;
                }
                let cells = element_children(row);
                let mut latex_cells = Vec::with_capacity(cells.len());
                for cell in cells {
                    if local_name(cell) != "mtd" {
                        return None;
                    }
                    latex_cells.push(convert_children(cell, variant)?);
                }
                latex_rows.push(latex_cells.join(" & "));
            }
            Some(format!(
                r"\begin{{matrix}}{}\end{{matrix}}",
                latex_rows.join(r" \\ ")
            ))
        }
        "mphantom" => {
            let inner = convert_children(node, variant)?;
            Some(format!(r"\phantom{{{inner}}}"))
        }
        // Unsupported complex Presentation MathML elements: return None so caller falls back cleanly.
        _ => None,
    }
}

fn convert_mi(raw: &str, variant: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(func) = map_known_function(trimmed) {
        return func.to_owned();
    }

    let mut mapped = String::new();
    let mut has_styled_unicode = false;
    for ch in trimmed.chars() {
        if let Some(cmd) = map_unicode_math_alphanum(ch) {
            has_styled_unicode = true;
            push_joined(&mut mapped, &cmd);
        } else if let Some(cmd) = map_unicode_symbol(ch) {
            push_joined(&mut mapped, cmd);
        } else {
            push_joined(&mut mapped, &escape_math_char(ch));
        }
    }

    if has_styled_unicode {
        return mapped;
    }

    if let Some(v) = variant {
        return apply_mathvariant(&mapped, v);
    }

    if trimmed.chars().count() > 1 && trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        return format!(r"\mathrm{{{trimmed}}}");
    }

    mapped
}

fn convert_mn(raw: &str, variant: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut mapped = String::new();
    for ch in trimmed.chars() {
        if let Some(cmd) = map_unicode_symbol(ch) {
            push_joined(&mut mapped, cmd);
        } else {
            mapped.push(ch);
        }
    }
    match variant {
        Some(v) if !v.eq_ignore_ascii_case("normal") => apply_mathvariant(&mapped, v),
        _ => mapped,
    }
}

fn convert_mo(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(func) = map_known_function(trimmed) {
        return func.to_owned();
    }
    let mut out = String::new();
    for ch in trimmed.chars() {
        if let Some(cmd) = map_unicode_symbol(ch) {
            push_joined(&mut out, cmd);
        } else {
            push_joined(&mut out, &escape_math_char(ch));
        }
    }
    out
}

fn convert_mtext(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    format!(r"\text{{{}}}", escape_latex_text(raw))
}

fn convert_mspace(node: Node<'_, '_>) -> String {
    let Some(width) = attr(node, "width").map(str::trim) else {
        return r"\,".to_owned();
    };
    if width.starts_with('-') {
        return r"\!".to_owned();
    }
    if width.starts_with("2em") {
        return r"\qquad".to_owned();
    }
    if width.starts_with("1em") {
        return r"\quad".to_owned();
    }
    r"\,".to_owned()
}

fn apply_mathvariant(content: &str, variant: &str) -> String {
    match variant.trim().to_ascii_lowercase().as_str() {
        "normal" => format!(r"\mathrm{{{content}}}"),
        "bold" => format!(r"\mathbf{{{content}}}"),
        "italic" => content.to_owned(),
        "bold-italic" => format!(r"\boldsymbol{{{content}}}"),
        "double-struck" => format!(r"\mathbb{{{content}}}"),
        "script" | "bold-script" => format!(r"\mathcal{{{content}}}"),
        "fraktur" | "bold-fraktur" => format!(r"\mathfrak{{{content}}}"),
        "sans-serif" | "bold-sans-serif" | "sans-serif-italic" | "sans-serif-bold-italic" => {
            format!(r"\mathsf{{{content}}}")
        }
        "monospace" => format!(r"\mathtt{{{content}}}"),
        _ => content.to_owned(),
    }
}

fn map_over_accent(over: &str, single_symbol: bool) -> Option<&'static str> {
    match over {
        "\u{00AF}" | "\u{203E}" | "\u{0304}" | "\u{0305}" | "\u{2014}" | "\u{2013}" | "-"
        | "\u{2212}" => Some(if single_symbol { r"\bar" } else { r"\overline" }),
        "^" | "\u{02C6}" | "\u{0302}" => Some(if single_symbol { r"\hat" } else { r"\widehat" }),
        "~" | "\u{02DC}" | "\u{0303}" => {
            Some(if single_symbol { r"\tilde" } else { r"\widetilde" })
        }
        "\u{2192}" | "\u{20D7}" => Some(if single_symbol {
            r"\vec"
        } else {
            r"\overrightarrow"
        }),
        "\u{2190}" => Some(r"\overleftarrow"),
        "\u{02D9}" | "\u{0307}" | "." => Some(r"\dot"),
        "\u{00A8}" | "\u{0308}" | ".." => Some(r"\ddot"),
        "\u{02D8}" | "\u{0306}" => Some(r"\breve"),
        "\u{02C7}" | "\u{030C}" => Some(r"\check"),
        "\u{00B4}" | "\u{0301}" => Some(r"\acute"),
        "`" | "\u{0300}" => Some(r"\grave"),
        "\u{23DE}" => Some(r"\overbrace"),
        _ => None,
    }
}

fn map_under_accent(under: &str) -> Option<&'static str> {
    match under {
        "_" | "\u{00AF}" | "\u{203E}" | "\u{0332}" | "\u{2014}" | "\u{2013}" | "-" => {
            Some(r"\underline")
        }
        "\u{23DF}" => Some(r"\underbrace"),
        _ => None,
    }
}

fn map_delimiter(delim: &str) -> String {
    match delim {
        "" => ".".to_owned(),
        "(" | ")" | "[" | "]" | "|" => delim.to_owned(),
        "{" => r"\{".to_owned(),
        "}" => r"\}".to_owned(),
        "\u{27E8}" | "\u{2329}" => r"\langle".to_owned(),
        "\u{27E9}" | "\u{232A}" => r"\rangle".to_owned(),
        "\u{230A}" => r"\lfloor".to_owned(),
        "\u{230B}" => r"\rfloor".to_owned(),
        "\u{2308}" => r"\lceil".to_owned(),
        "\u{2309}" => r"\rceil".to_owned(),
        "\u{2016}" => r"\|".to_owned(),
        _ => ".".to_owned(),
    }
}

fn is_large_operator(latex: &str) -> bool {
    matches!(
        latex.trim(),
        r"\sum"
            | r"\prod"
            | r"\coprod"
            | r"\int"
            | r"\iint"
            | r"\iiint"
            | r"\oint"
            | r"\bigcup"
            | r"\bigcap"
            | r"\bigoplus"
            | r"\bigotimes"
            | r"\bigvee"
            | r"\bigwedge"
            | r"\lim"
            | r"\limsup"
            | r"\liminf"
            | r"\sup"
            | r"\inf"
            | r"\max"
            | r"\min"
    )
}

fn is_single_symbol(latex: &str) -> bool {
    let trimmed = latex.trim();
    trimmed.chars().count() == 1
        || (trimmed.starts_with('\\')
            && trimmed[1..].chars().all(|c| c.is_ascii_alphabetic()))
}

fn wrap_script_base(base: &str) -> String {
    let trimmed = base.trim();
    if is_single_symbol(trimmed) {
        trimmed.to_owned()
    } else {
        format!("{{{trimmed}}}")
    }
}

fn map_known_function(name: &str) -> Option<&'static str> {
    match name {
        "sin" => Some(r"\sin"),
        "cos" => Some(r"\cos"),
        "tan" => Some(r"\tan"),
        "cot" => Some(r"\cot"),
        "sec" => Some(r"\sec"),
        "csc" => Some(r"\csc"),
        "arcsin" => Some(r"\arcsin"),
        "arccos" => Some(r"\arccos"),
        "arctan" => Some(r"\arctan"),
        "sinh" => Some(r"\sinh"),
        "cosh" => Some(r"\cosh"),
        "tanh" => Some(r"\tanh"),
        "coth" => Some(r"\coth"),
        "exp" => Some(r"\exp"),
        "log" => Some(r"\log"),
        "ln" => Some(r"\ln"),
        "lim" => Some(r"\lim"),
        "limsup" => Some(r"\limsup"),
        "liminf" => Some(r"\liminf"),
        "sup" => Some(r"\sup"),
        "inf" => Some(r"\inf"),
        "max" => Some(r"\max"),
        "min" => Some(r"\min"),
        "arg" => Some(r"\arg"),
        "deg" => Some(r"\deg"),
        "det" => Some(r"\det"),
        "dim" => Some(r"\dim"),
        "gcd" => Some(r"\gcd"),
        "hom" => Some(r"\hom"),
        "ker" => Some(r"\ker"),
        "Pr" => Some(r"\Pr"),
        "mod" => Some(r"\bmod"),
        _ => None,
    }
}

/// Map Unicode Mathematical Alphanumeric Symbols (U+1D400..U+1D7FF) and
/// Letterlike Symbols (ℝ, ℂ, ℕ, ℤ, ℚ, ℙ, ℍ, etc.) to LaTeX commands.
fn map_unicode_math_alphanum(ch: char) -> Option<String> {
    match ch {
        // Double-struck letterlike symbols
        '\u{2102}' => Some(r"\mathbb{C}".to_owned()),
        '\u{210D}' => Some(r"\mathbb{H}".to_owned()),
        '\u{2115}' => Some(r"\mathbb{N}".to_owned()),
        '\u{2119}' => Some(r"\mathbb{P}".to_owned()),
        '\u{211A}' => Some(r"\mathbb{Q}".to_owned()),
        '\u{211D}' => Some(r"\mathbb{R}".to_owned()),
        '\u{2124}' => Some(r"\mathbb{Z}".to_owned()),
        // Script / Fraktur letterlike symbols
        '\u{210B}' => Some(r"\mathcal{H}".to_owned()),
        '\u{210C}' => Some(r"\mathfrak{H}".to_owned()),
        '\u{2110}' => Some(r"\mathcal{I}".to_owned()),
        '\u{2111}' => Some(r"\mathfrak{I}".to_owned()),
        '\u{2112}' => Some(r"\mathcal{L}".to_owned()),
        '\u{2113}' => Some(r"\ell".to_owned()),
        '\u{2118}' => Some(r"\wp".to_owned()),
        '\u{211B}' => Some(r"\mathcal{R}".to_owned()),
        '\u{211C}' => Some(r"\mathfrak{R}".to_owned()),
        '\u{2128}' => Some(r"\mathfrak{Z}".to_owned()),
        '\u{212C}' => Some(r"\mathcal{B}".to_owned()),
        '\u{2130}' => Some(r"\mathcal{E}".to_owned()),
        '\u{2131}' => Some(r"\mathcal{F}".to_owned()),
        '\u{2133}' => Some(r"\mathcal{M}".to_owned()),
        // Mathematical Bold Capital A-Z (U+1D400..=U+1D419)
        '\u{1D400}'..='\u{1D419}' => {
            let c = char::from(b'A' + (ch as u32 - 0x1D400) as u8);
            Some(format!(r"\mathbf{{{c}}}"))
        }
        // Mathematical Bold Small a-z (U+1D41A..=U+1D433)
        '\u{1D41A}'..='\u{1D433}' => {
            let c = char::from(b'a' + (ch as u32 - 0x1D41A) as u8);
            Some(format!(r"\mathbf{{{c}}}"))
        }
        // Mathematical Italic Capital A-Z (U+1D434..=U+1D44D)
        '\u{1D434}'..='\u{1D44D}' => {
            let c = char::from(b'A' + (ch as u32 - 0x1D434) as u8);
            Some(c.to_string())
        }
        // Mathematical Italic Small a-z (U+1D44E..=U+1D467)
        '\u{1D44E}'..='\u{1D467}' => {
            let c = char::from(b'a' + (ch as u32 - 0x1D44E) as u8);
            Some(c.to_string())
        }
        // Mathematical Script Capital A-Z (U+1D49C..=U+1D4B5)
        '\u{1D49C}'..='\u{1D4B5}' => {
            let c = char::from(b'A' + (ch as u32 - 0x1D49C) as u8);
            Some(format!(r"\mathcal{{{c}}}"))
        }
        // Mathematical Fraktur Capital A-Z (U+1D504..=U+1D51D)
        '\u{1D504}'..='\u{1D51D}' => {
            let c = char::from(b'A' + (ch as u32 - 0x1D504) as u8);
            Some(format!(r"\mathfrak{{{c}}}"))
        }
        // Mathematical Fraktur Small a-z (U+1D51E..=U+1D537)
        '\u{1D51E}'..='\u{1D537}' => {
            let c = char::from(b'a' + (ch as u32 - 0x1D51E) as u8);
            Some(format!(r"\mathfrak{{{c}}}"))
        }
        // Mathematical Double-Struck Capital A-Z (U+1D538..=U+1D551)
        '\u{1D538}'..='\u{1D551}' => {
            let c = char::from(b'A' + (ch as u32 - 0x1D538) as u8);
            Some(format!(r"\mathbb{{{c}}}"))
        }
        _ => None,
    }
}

fn map_unicode_symbol(ch: char) -> Option<&'static str> {
    match ch {
        // Greek lowercase
        'α' => Some(r"\alpha"),
        'β' => Some(r"\beta"),
        'γ' => Some(r"\gamma"),
        'δ' => Some(r"\delta"),
        'ε' => Some(r"\varepsilon"),
        'ϵ' => Some(r"\epsilon"),
        'ζ' => Some(r"\zeta"),
        'η' => Some(r"\eta"),
        'θ' => Some(r"\theta"),
        'ϑ' => Some(r"\vartheta"),
        'ι' => Some(r"\iota"),
        'κ' => Some(r"\kappa"),
        'λ' => Some(r"\lambda"),
        'μ' => Some(r"\mu"),
        'ν' => Some(r"\nu"),
        'ξ' => Some(r"\xi"),
        'π' => Some(r"\pi"),
        'ϖ' => Some(r"\varpi"),
        'ρ' => Some(r"\rho"),
        'ϱ' => Some(r"\varrho"),
        'σ' => Some(r"\sigma"),
        'ς' => Some(r"\varsigma"),
        'τ' => Some(r"\tau"),
        'υ' => Some(r"\upsilon"),
        'φ' => Some(r"\varphi"),
        'ϕ' => Some(r"\phi"),
        'χ' => Some(r"\chi"),
        'ψ' => Some(r"\psi"),
        'ω' => Some(r"\omega"),
        // Greek uppercase
        'Γ' => Some(r"\Gamma"),
        'Δ' => Some(r"\Delta"),
        'Θ' => Some(r"\Theta"),
        'Λ' => Some(r"\Lambda"),
        'Ξ' => Some(r"\Xi"),
        'Π' => Some(r"\Pi"),
        'Σ' => Some(r"\Sigma"),
        'Υ' => Some(r"\Upsilon"),
        'Φ' => Some(r"\Phi"),
        'Ψ' => Some(r"\Psi"),
        'Ω' => Some(r"\Omega"),
        // Operators & arithmetic
        '\u{2212}' => Some("-"),
        '±' => Some(r"\pm"),
        '∓' => Some(r"\mp"),
        '×' => Some(r"\times"),
        '÷' => Some(r"\div"),
        '·' | '⋅' => Some(r"\cdot"),
        '∗' => Some(r"\ast"),
        '∘' => Some(r"\circ"),
        '∙' => Some(r"\bullet"),
        '⊕' => Some(r"\oplus"),
        '⊗' => Some(r"\otimes"),
        '⊖' => Some(r"\ominus"),
        '⊙' => Some(r"\odot"),
        '†' => Some(r"\dagger"),
        '‡' => Some(r"\ddagger"),
        '∖' => Some(r"\setminus"),
        // Relations
        '≤' | '⩽' => Some(r"\le"),
        '≥' | '⩾' => Some(r"\ge"),
        '≠' => Some(r"\ne"),
        '≈' => Some(r"\approx"),
        '≡' => Some(r"\equiv"),
        '≢' => Some(r"\not\equiv"),
        '∼' => Some(r"\sim"),
        '≃' => Some(r"\simeq"),
        '≅' => Some(r"\cong"),
        '∝' => Some(r"\propto"),
        '≪' => Some(r"\ll"),
        '≫' => Some(r"\gg"),
        '≺' => Some(r"\prec"),
        '≻' => Some(r"\succ"),
        '⪯' => Some(r"\preceq"),
        '⪰' => Some(r"\succeq"),
        '⊥' => Some(r"\perp"),
        '∥' => Some(r"\parallel"),
        '∣' => Some(r"\mid"),
        // Sets & logic
        '∈' => Some(r"\in"),
        '∉' => Some(r"\notin"),
        '∋' => Some(r"\ni"),
        '⊂' => Some(r"\subset"),
        '⊃' => Some(r"\supset"),
        '⊆' => Some(r"\subseteq"),
        '⊇' => Some(r"\supseteq"),
        '⊄' => Some(r"\not\subset"),
        '∪' => Some(r"\cup"),
        '∩' => Some(r"\cap"),
        '⋃' => Some(r"\bigcup"),
        '⋂' => Some(r"\bigcap"),
        '∅' => Some(r"\emptyset"),
        '∀' => Some(r"\forall"),
        '∃' => Some(r"\exists"),
        '¬' => Some(r"\neg"),
        '∧' => Some(r"\wedge"),
        '∨' => Some(r"\vee"),
        '⊢' => Some(r"\vdash"),
        '⊨' => Some(r"\models"),
        // Arrows
        '→' => Some(r"\to"),
        '←' => Some(r"\leftarrow"),
        '↔' => Some(r"\leftrightarrow"),
        '⇒' => Some(r"\Rightarrow"),
        '⇐' => Some(r"\Leftarrow"),
        '⇔' => Some(r"\Leftrightarrow"),
        '↦' => Some(r"\mapsto"),
        '↑' => Some(r"\uparrow"),
        '↓' => Some(r"\downarrow"),
        '⟶' => Some(r"\longrightarrow"),
        '⟵' => Some(r"\longleftarrow"),
        '⟹' => Some(r"\Longrightarrow"),
        '⟸' => Some(r"\Longleftarrow"),
        '⟺' => Some(r"\Longleftrightarrow"),
        // Calculus & large operators
        '∑' => Some(r"\sum"),
        '∏' => Some(r"\prod"),
        '∐' => Some(r"\coprod"),
        '∫' => Some(r"\int"),
        '∬' => Some(r"\iint"),
        '∭' => Some(r"\iiint"),
        '∮' => Some(r"\oint"),
        '∞' => Some(r"\infty"),
        '∂' => Some(r"\partial"),
        '∇' => Some(r"\nabla"),
        // Delimiters & misc
        '⟨' | '〈' => Some(r"\langle"),
        '⟩' | '〉' => Some(r"\rangle"),
        '⌊' => Some(r"\lfloor"),
        '⌋' => Some(r"\rfloor"),
        '⌈' => Some(r"\lceil"),
        '⌉' => Some(r"\rceil"),
        '‖' => Some(r"\|"),
        '…' => Some(r"\dots"),
        '⋯' => Some(r"\cdots"),
        '⋮' => Some(r"\vdots"),
        '⋱' => Some(r"\ddots"),
        '′' => Some("'"),
        '″' => Some("''"),
        '°' => Some(r"^\circ"),
        '∠' => Some(r"\angle"),
        'ℏ' => Some(r"\hbar"),
        'ℵ' => Some(r"\aleph"),
        // Invisible MathML operators (FunctionApplication, InvisibleTimes, InvisibleSeparator)
        '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}' => Some(""),
        _ => None,
    }
}

fn escape_math_char(ch: char) -> String {
    match ch {
        '{' => r"\{".to_owned(),
        '}' => r"\}".to_owned(),
        '%' => r"\%".to_owned(),
        '#' => r"\#".to_owned(),
        '&' => r"\&".to_owned(),
        '$' => r"\$".to_owned(),
        '_' => r"\_".to_owned(),
        '\\' => r"\backslash".to_owned(),
        _ => ch.to_string(),
    }
}

fn escape_latex_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\textbackslash{}"),
            '{' => out.push_str(r"\{"),
            '}' => out.push_str(r"\}"),
            '#' => out.push_str(r"\#"),
            '$' => out.push_str(r"\$"),
            '%' => out.push_str(r"\%"),
            '&' => out.push_str(r"\&"),
            '_' => out.push_str(r"\_"),
            '^' => out.push_str(r"\^{}"),
            '~' => out.push_str(r"\~{}"),
            _ => out.push(ch),
        }
    }
    out
}

fn push_joined(out: &mut String, part: &str) {
    if part.is_empty() {
        return;
    }
    if needs_command_separator(out, part) {
        out.push(' ');
    }
    out.push_str(part);
}

fn needs_command_separator(out: &str, next: &str) -> bool {
    let Some(first) = next.chars().next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let Some(bs) = out.rfind('\\') else {
        return false;
    };
    let tail = &out[bs + 1..];
    !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphabetic())
}

fn element_children<'a, 'input>(node: Node<'a, 'input>) -> Vec<Node<'a, 'input>> {
    node.children().filter(Node::is_element).collect()
}

fn collect_raw_text(node: Node<'_, '_>) -> String {
    node.descendants()
        .filter(Node::is_text)
        .filter_map(|n| n.text())
        .collect()
}

fn local_name<'a>(node: Node<'a, '_>) -> &'a str {
    node.tag_name().name()
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name().eq_ignore_ascii_case(name))
        .map(|a| a.value())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_math(xml: &str) -> Option<ExtractedMath> {
        let doc = roxmltree::Document::parse(xml).unwrap();
        extract_mathml(doc.root_element())
    }

    #[test]
    fn prefers_tex_annotation_when_present() {
        let xml = r#"<math display="block"><semantics><mrow><mi>x</mi></mrow><annotation encoding="application/x-tex">\frac{a}{b}</annotation></semantics></math>"#;
        let extracted = parse_math(xml).unwrap();
        assert_eq!(extracted.latex, r"\frac{a}{b}");
        assert!(extracted.display);
    }

    #[test]
    fn converts_issue_167_notation_formulas() {
        // ℝ^n
        let rn = parse_math(r#"<math><msup><mi>ℝ</mi><mi>n</mi></msup></math>"#).unwrap();
        assert_eq!(rn.latex, r"{\mathbb{R}}^{n}");
        assert!(!rn.display);

        // S^2
        let s2 = parse_math(r#"<math><msup><mi>S</mi><mn>2</mn></msup></math>"#).unwrap();
        assert_eq!(s2.latex, "S^{2}");

        // \bar{D}^n
        let dn = parse_math(
            r#"<math><msup><mover><mi>D</mi><mo>¯</mo></mover><mi>n</mi></msup></math>"#,
        )
        .unwrap();
        assert_eq!(dn.latex, r"{\bar{D}}^{n}");
    }

    #[test]
    fn converts_mroot_with_correct_argument_order() {
        let xml = r#"<math><mroot><mi>x</mi><mn>3</mn></mroot></math>"#;
        let extracted = parse_math(xml).unwrap();
        assert_eq!(extracted.latex, r"\sqrt[3]{x}");
    }

    #[test]
    fn converts_mfenced_and_matrix() {
        let fenced =
            parse_math(r#"<math><mfenced open="[" close="]" separators=";"><mi>a</mi><mi>b</mi></mfenced></math>"#)
                .unwrap();
        assert_eq!(fenced.latex, r"\left[a;b\right]");

        let matrix = parse_math(
            r#"<math><mtable><mtr><mtd><mn>1</mn></mtd><mtd><mn>2</mn></mtd></mtr><mtr><mtd><mn>3</mn></mtd><mtd><mn>4</mn></mtd></mtr></mtable></math>"#,
        )
        .unwrap();
        assert_eq!(matrix.latex, r"\begin{matrix}1 & 2 \\ 3 & 4\end{matrix}");
    }

    #[test]
    fn returns_none_for_unsupported_elements() {
        let xml = r#"<math alttext="fallback"><mmultiscripts><mi>X</mi><mi>a</mi><mi>b</mi></mmultiscripts></math>"#;
        assert!(parse_math(xml).is_none());
    }

    #[test]
    fn scoped_semantics_and_command_boundaries_and_nested_scripts() {
        // Sub-expression semantics annotation must not discard sibling terms
        let scoped = parse_math(
            r#"<math><mrow><semantics><mi>x</mi><annotation encoding="application/x-tex">\alpha</annotation></semantics><mo>+</mo><mi>y</mi></mrow></math>"#,
        )
        .unwrap();
        assert_eq!(scoped.latex, r"\alpha+y");

        // mfenced command delimiter must keep space before identifier
        let angle = parse_math(
            r#"<math><mfenced open="⟨" close="⟩"><mi>a</mi><mi>b</mi></mfenced></math>"#,
        )
        .unwrap();
        assert_eq!(angle.latex, r"\left\langle a,b\right\rangle");

        // Nested superscripts must group the inner superscript expression
        let nested = parse_math(
            r#"<math><msup><msup><mi>ℝ</mi><mn>2</mn></msup><mn>3</mn></msup></math>"#,
        )
        .unwrap();
        assert_eq!(nested.latex, r"{{\mathbb{R}}^{2}}^{3}");

        // mover with accent="false" should not map to an accent macro
        let mover_non_accent = parse_math(
            r#"<math><mover accent="false"><mi>x</mi><mo>→</mo></mover></math>"#,
        )
        .unwrap();
        assert_eq!(mover_non_accent.latex, r"\overset{\to}{x}");
    }
}
