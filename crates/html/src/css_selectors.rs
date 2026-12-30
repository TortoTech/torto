//! Bounded selector matching, indexed by the rightmost simple selector.
use super::SimpleSelector;
use roxmltree::Node;

pub(super) struct Selector {
    parts: Vec<SimpleSelector>,
    links: Vec<Link>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Descendant,
    Child,
    Adjacent,
}

impl Selector {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 1024 { return None; }
        let tokens = raw.replace('>', " > ").replace('+', " + ");
        let mut parts = Vec::new();
        let mut links = Vec::new();
        let mut link = None;
        for token in tokens.split_ascii_whitespace() {
            if matches!(token, ">" | "+") {
                if parts.is_empty() || link.is_some() { return None; }
                link = Some(if token == ">" { Link::Child } else { Link::Adjacent });
            } else {
                if parts.len() == 16 { return None; }
                let part = SimpleSelector::parse(token)?;
                if !parts.is_empty() { links.push(link.take().unwrap_or(Link::Descendant)); }
                parts.push(part);
            }
        }
        if parts.is_empty() || link.is_some() { return None; }
        Some(Self { parts, links })
    }

    pub(super) fn target(&self) -> &SimpleSelector { self.parts.last().unwrap() }

    pub(super) fn specificity(&self) -> u16 {
        self.parts.iter().fold(0u16, |sum, part| sum.saturating_add(part.specificity()))
    }

    // Sibling chains stay on the same level. After matching them the
    // remaining ancestors are identical, so no additional search is needed.
    fn match_level(&self, mut index: usize, mut node: Node<'_, '_>) -> Option<usize> {
        loop {
            if !self.parts[index].matches(node) { return None; }
            if index == 0 || self.links[index - 1] != Link::Adjacent { return Some(index); }
            node = node.prev_sibling_element()?;
            index -= 1;
        }
    }

    pub(super) fn matches(&self, node: Node<'_, '_>) -> bool {
        if !node.is_element() { return false; }
        let Some(start) = self.match_level(self.parts.len()-1, node) else { return false };
        if start == 0 { return true; }
        // Carry all viable ancestor matches, including alternatives where a
        // nearer matching descendant fails a subsequent child constraint.
        let mut pending = 1u16 << (start - 1);
        for parent in node.ancestors().skip(1).filter(Node::is_element).take(512) {
            let mut next = 0u16;
            for index in 0..self.links.len() {
                let bit = 1 << index;
                if pending & bit == 0 { continue; }
                if let Some(index) = self.match_level(index, parent) {
                    if index == 0 { return true; }
                    next |= 1 << (index - 1);
                }
                if self.links[index] == Link::Descendant { next |= bit; }
            }
            if next == 0 { return false; }
            pending = next;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StyleSheet;
    use roxmltree::Document;

    #[test]
    fn unicode_compound_selectors_match_and_invalid_tails_are_ignored() {
        let doc = Document::parse(r#"<p id="p宋" class="font宋体 中文 x😀">Text</p>"#).unwrap();
        let mut sheet = StyleSheet::default();
        sheet.add_css("p.font宋体#p宋 {color:red} .中文.x😀 {font-weight:bold} .a!宋 {font-style:italic}");
        let properties = sheet.cascaded_properties(doc.root_element());
        assert_eq!(properties["color"], "red");
        assert_eq!(properties["font-weight"], "bold");
        assert!(!properties.contains_key("font-style"));
        for raw in [".font宋体", "#id宋", ".宋体", "p.宋体.中文", "p#p宋", ".x😀"] {
            assert!(Selector::parse(raw).is_some(), "{raw}");
        }
    }

    #[test]
    fn adjacent_paragraphs_skip_text_and_comments_but_not_elements() {
        let doc = Document::parse("<html><body><hr/><div><p/> <!-- separator --> <p/><p id='last'/></div></body></html>").unwrap();
        let target = doc.descendants().find(|n| n.attribute("id") == Some("last")).unwrap();
        for s in ["p+p", "body > hr + div p + p + p", "hr+div>p+p+p"] {
            assert!(Selector::parse(s).unwrap().matches(target), "{s}");
        }
        for s in ["div+p", "p + p + p + p", "body hr > div p+p"] {
            assert!(!Selector::parse(s).unwrap().matches(target), "{s}");
        }
    }

    #[test]
    fn descendant_overrides_inheritance_and_child_constraints_backtrack() {
        let doc = Document::parse("<figure class='a'><div class='b'><aside><div class='b'><p id='cell'>Text</p></div></aside></div><p id='note'>Note</p></figure>").unwrap();
        let mut sheet = StyleSheet::default();
        sheet.add_css("figure {font-weight:bold} .a > .b p {font-weight:normal} figure > p {font-style:italic} .missing p {font-weight:bold}");
        let cell = doc.descendants().find(|n| n.attribute("id") == Some("cell")).unwrap();
        let note = doc.descendants().find(|n| n.attribute("id") == Some("note")).unwrap();
        assert_eq!(sheet.cascaded_properties(cell).get("font-weight").unwrap(), "normal");
        assert!(!sheet.cascaded_properties(cell).contains_key("font-style"));
        assert_eq!(sheet.cascaded_properties(note).get("font-style").unwrap(), "italic");
        assert!(Selector::parse("figure > > p").is_none());
        assert!(Selector::parse("figure >").is_none());
        for unsupported in ["p ++ p", "p +", "+ p", "p:hover", "p[x]", "* p"] {
            assert!(Selector::parse(unsupported).is_none());
        }
    }
}
