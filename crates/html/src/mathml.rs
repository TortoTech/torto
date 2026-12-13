mod legacy_notes;

use std::fmt::Write as _;

use rebook_publication::MathSource;
use roxmltree::Node;

const NAMESPACE: &str = "http://www.w3.org/1998/Math/MathML";
const MAX_BYTES: usize = 256 * 1024;
const MAX_DEPTH: usize = 128;

pub(crate) fn is_display_mathml(node: Node<'_, '_>) -> bool {
    attr(node, "display").is_some_and(|v| v.eq_ignore_ascii_case("block"))
        || attr(node, "mode").is_some_and(|v| v.eq_ignore_ascii_case("display"))
}

pub(crate) fn extract_mathml(math: Node<'_, '_>) -> MathSource {
    let fallback = attr(math, "alttext")
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let mut readable = Vec::new();
            collect_readable_text(math, &mut readable, 0);
            (!readable.is_empty()).then(|| readable.join(" "))
        });
    let mut children = math.children().filter(|node| {
        node.is_element()
            || (node.is_text() && node.text().is_some_and(|text| !text.trim().is_empty()))
    });
    // A nested annotation describes only its own expression. A TeX fallback
    // for the whole <math> is valid only when <semantics> wraps all of it.
    let tex_annotation = children
        .next()
        .filter(|node| named(*node, "semantics") && children.next().is_none())
        .and_then(find_tex_annotation);
    let mut mathml = String::new();
    if serialize(math, &mut mathml, 0).is_err() {
        mathml.clear();
    }
    MathSource::PresentationMathMl {
        mathml,
        tex_annotation,
        fallback,
    }
}

pub(crate) fn legacy_note_latex(markup: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(markup).ok()?;
    legacy_notes::latex_key(doc.root_element())
}

fn named(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name().eq_ignore_ascii_case(name)
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name().eq_ignore_ascii_case(name))
        .map(|attr| attr.value())
}

fn collect_readable_text<'a>(node: Node<'a, '_>, out: &mut Vec<&'a str>, depth: usize) {
    if depth > MAX_DEPTH || named(node, "annotation") || named(node, "annotation-xml") {
        return;
    }
    if node.is_text() {
        if let Some(text) = node.text().map(str::trim).filter(|text| !text.is_empty()) {
            out.push(text);
        }
    } else {
        for child in node.children() {
            collect_readable_text(child, out, depth + 1);
        }
    }
}

fn find_tex_annotation(semantics: Node<'_, '_>) -> Option<String> {
    semantics
        .children()
        .filter(|node| named(*node, "annotation"))
        .find_map(|node| {
            let encoding = attr(node, "encoding")?.trim().to_ascii_lowercase();
            if !matches!(
                encoding.as_str(),
                "application/x-tex"
                    | "application/x-latex"
                    | "text/x-tex"
                    | "text/x-latex"
                    | "tex"
                    | "latex"
            ) {
                return None;
            }
            let text: String = node
                .children()
                .filter(Node::is_text)
                .filter_map(|n| n.text())
                .collect();
            let text = text.trim();
            (!text.is_empty() && text.len() <= MAX_BYTES).then(|| text.to_owned())
        })
}

fn escape(output: &mut String, text: &str) {
    for ch in text.chars() {
        output.push_str(match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\r' => "&#13;",
            '\n' => "&#10;",
            '\t' => "&#9;",
            _ => {
                output.push(ch);
                continue;
            }
        });
    }
}

fn serialize(node: Node<'_, '_>, out: &mut String, depth: usize) -> Result<(), ()> {
    if depth > MAX_DEPTH || out.len() > MAX_BYTES {
        return Err(());
    }
    if node.is_text() {
        escape(out, node.text().unwrap_or_default());
        return (out.len() <= MAX_BYTES).then_some(()).ok_or(());
    }
    if !node.is_element() {
        return Ok(());
    }
    let tag = node.tag_name();
    let name = tag.name();
    let namespace = tag.namespace().or((depth == 0).then_some(NAMESPACE));
    write!(out, "<{name}").map_err(|_| ())?;
    // Declare the expanded name's namespace on transitions, including at the
    // root, where a source prefix may have been declared on an XHTML ancestor.
    if depth == 0 || namespace != node.parent_element().and_then(|n| n.tag_name().namespace()) {
        out.push_str(" xmlns=\"");
        escape(out, namespace.unwrap_or_default());
        out.push('"');
    }
    let mut prefixes = Vec::new();
    for attr in node.attributes() {
        out.push(' ');
        if let Some(uri) = attr.namespace() {
            let prefix = node
                .namespaces()
                .find(|ns| ns.uri() == uri && ns.name().is_some())
                .and_then(|ns| ns.name())
                .ok_or(())?;
            if prefix != "xml" && !prefixes.contains(&prefix) {
                prefixes.push(prefix);
                write!(out, "xmlns:{prefix}=\"").map_err(|_| ())?;
                escape(out, uri);
                out.push_str("\" ");
            }
            write!(out, "{prefix}:").map_err(|_| ())?;
        }
        write!(out, "{}=\"", attr.name()).map_err(|_| ())?;
        escape(out, attr.value());
        out.push('"');
    }
    out.push('>');
    for child in node.children() {
        serialize(child, out, depth + 1)?;
    }
    write!(out, "</{name}>").map_err(|_| ())?;
    (out.len() <= MAX_BYTES).then_some(()).ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_namespace_attributes_text_and_annotation() {
        let doc = roxmltree::Document::parse(r#"<html xmlns:m="http://www.w3.org/1998/Math/MathML"><m:math display="block" alttext="fraction"><m:semantics><m:mfrac><m:mi mathvariant="bold">x</m:mi><m:mtext>中文 &amp; &lt;</m:mtext></m:mfrac><m:annotation encoding="application/x-tex">\frac{x}{y}</m:annotation></m:semantics></m:math></html>"#).unwrap();
        let node = doc.root_element().first_element_child().unwrap();
        let source = extract_mathml(node);
        assert!(is_display_mathml(node));
        assert_eq!(source.readable_text(), "fraction");
        assert_eq!(source.as_latex(), Some(r"\frac{x}{y}"));
        let MathSource::PresentationMathMl { mathml, .. } = source else {
            panic!()
        };
        let standalone = roxmltree::Document::parse(&mathml).unwrap();
        assert_eq!(
            standalone.root_element().tag_name().namespace(),
            Some(NAMESPACE)
        );
        let text = standalone
            .descendants()
            .find(|n| named(*n, "mtext"))
            .unwrap();
        assert_eq!(text.text(), Some("中文 & <"));
        assert!(mathml.contains("mathvariant=\"bold\""));
    }

    #[test]
    fn legacy_note_key_can_be_recovered_from_native_markup() {
        let doc =
            roxmltree::Document::parse("<math><mfrac><mi>a</mi><mi>b</mi></mfrac></math>").unwrap();
        let MathSource::PresentationMathMl { mathml, .. } = extract_mathml(doc.root_element())
        else {
            panic!("expected MathML");
        };
        assert_eq!(legacy_note_latex(&mathml).as_deref(), Some(r"\frac{a}{b}"));
    }

    #[test]
    fn nested_annotation_does_not_replace_sibling_terms() {
        let doc = roxmltree::Document::parse(
            r#"<math>
            <semantics><mi>x</mi><annotation encoding="application/x-tex">x</annotation></semantics>
            <mo>+</mo><mi>y</mi></math>"#,
        )
        .unwrap();
        let source = extract_mathml(doc.root_element());
        assert_eq!(source.as_latex(), None);
        assert_eq!(source.readable_text(), "x + y");
    }

    #[test]
    fn readable_text_excludes_semantic_annotations() {
        let doc = roxmltree::Document::parse(r#"<math><semantics><mi>α</mi><annotation encoding="LaTeX">\alpha</annotation><annotation-xml><fake>hidden</fake></annotation-xml></semantics></math>"#).unwrap();
        let source = extract_mathml(doc.root_element());
        assert_eq!(source.readable_text(), "α");
        assert_eq!(source.copy_text(), r"\alpha");
    }
}
