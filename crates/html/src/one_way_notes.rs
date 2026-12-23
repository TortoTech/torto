//! One-way references in prose, with or without publisher styling.
use super::*;
use rebook_publication::split_note_number;

#[derive(Clone, Copy)]
enum Marker {
    Number(u16),
    Symbol,
}

pub(super) struct Reference {
    offset: usize,
    fragment: String,
    marker: Marker,
}
pub(super) type Pending = HashMap<PublicationUrl, Vec<Reference>>;

fn excluded(node: Node<'_, '_>, allow_list: bool) -> bool {
    node.ancestors().filter(Node::is_element).any(|part| {
        matches!(
            part.tag_name().name(),
            "nav"
                | "table"
                | "figure"
                | "figcaption"
                | "caption"
                | "math"
                | "pre"
                | "code"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        ) || (!allow_list && matches!(part.tag_name().name(), "ol" | "ul" | "li"))
            || page_markers::is_marker(part)
            || ["role", "type", "rel"]
                .into_iter()
                .filter_map(|attr| attribute_local(part, attr))
                .flat_map(str::split_ascii_whitespace)
                .any(|s| {
                    matches!(
                        s,
                        "toc"
                            | "doc-toc"
                            | "index"
                            | "doc-index"
                            | "index-locator"
                            | "page-list"
                            | "doc-pagelist"
                            | "bibliography"
                            | "doc-bibliography"
                            | "doc-biblioref"
                            | "heading"
                            | "navigation"
                            | "math"
                    )
                })
    })
}

fn reference(node: Node<'_, '_>, linked: bool) -> Option<Marker> {
    let text = node_text(node);
    let marker = match split_note_number(&text) {
        Some((number, "")) => Marker::Number(number),
        _ if linked && rebook_publication::is_note_symbol(&text) => Marker::Symbol,
        _ => return None,
    };
    // Superscript references already have a dedicated layout/translation path.
    if excluded(node, matches!(marker, Marker::Symbol))
        || node.ancestors().any(|n| n.has_tag_name("sup"))
        || node.descendants().any(|n| n.has_tag_name("sup"))
        || !node.ancestors().any(|n| n.has_tag_name("p"))
        || !link_has_preceding_block_text(node)
    {
        return None;
    }
    Some(marker)
}

// The destination ID may sit on the paragraph, on the label, or on an empty
// anchor immediately *after* the label. Do not match IDs buried in later prose.
fn definition<'a, 'i>(target: Node<'a, 'i>, number: u16) -> Option<Node<'a, 'i>> {
    let paragraph = target.ancestors().find(|n| n.has_tag_name("p"))?;
    if excluded(target, false)
        || paragraph
            .descendants()
            .any(|n| n.has_tag_name("math") || page_markers::is_marker(n))
    {
        return None;
    }
    if paragraph.descendants().any(|n| {
        n.has_tag_name("a")
            && attribute_local(n, "href").is_some()
            && !link_has_preceding_block_text(n)
    }) {
        return None;
    }
    let text = node_text(paragraph);
    let (label, body) = split_note_number(&text)?;
    if number != label
        || body.starts_with(['=', '+', '×', '÷', '−', '≤', '≥'])
        || !body.chars().any(char::is_alphabetic)
    {
        return None;
    }
    if target != paragraph {
        let prefix: usize = paragraph
            .descendants()
            .take_while(|n| *n != target)
            .filter(Node::is_text)
            .filter_map(|n| n.text())
            .map(str::len)
            .sum();
        if prefix > text.len() - body.len() {
            return None;
        }
    }
    Some(paragraph)
}

pub(super) fn collect(
    anchors: &[Node<'_, '_>],
    targets: &[Option<PublicationUrl>],
    fragments: &HashMap<String, Node<'_, '_>>,
    base: &PublicationUrl,
    hints: SectionParseHints<'_>,
    roles: &mut HashMap<usize, LinkRole>,
    definitions: &mut HashSet<roxmltree::NodeId>,
) -> Pending {
    let mut pending = Pending::new();
    if hints.note_section
        || hints
            .navigation_documents
            .iter()
            .any(|url| url.path() == base.path())
    {
        return pending;
    }
    let headings = std::cell::OnceCell::new();
    for (&node, target) in anchors.iter().zip(targets) {
        let Some(target) = target else { continue };
        let Some(fragment) = target.fragment() else {
            continue;
        };
        let offset = node.range().start;
        if roles.contains_key(&offset) || target.website_url().is_some() {
            continue;
        }
        let Some(marker) = reference(node, target.path() != base.path()) else {
            continue;
        };
        if target.path() == base.path() {
            if let Marker::Number(number) = marker
                && let Some(&dest) = fragments.get(fragment)
                && !headings
                    .get_or_init(|| hints.heading_targets.iter().collect::<HashSet<_>>())
                    .contains(target)
                && let Some(p) = definition(dest, number)
                && !node.ancestors().any(|n| n == p)
            {
                roles.insert(offset, LinkRole::FootnoteReference);
                definitions.insert(p.id());
            }
        } else if hints.linked_footnote_document.is_some()
            && !hints
                .navigation_documents
                .iter()
                .any(|url| url.path() == target.path())
        {
            pending
                .entry(target.resource_url())
                .or_default()
                .push(Reference {
                    offset,
                    fragment: fragment.to_owned(),
                    marker,
                });
        }
    }
    pending
}

pub fn is_notes_title(value: &str) -> bool {
    // Match "Appendix C. NOTES" and "C. Notes", including nonbreaking spaces.
    if is_note_section_label(value) {
        return true;
    }
    let Some((prefix, title)) = value.split_once(['.', '．']) else {
        return false;
    };
    let mut words = prefix.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    let ordinal = if first.eq_ignore_ascii_case("appendix") || first == "附录" {
        words.next().unwrap_or_default()
    } else {
        first
    };
    words.next().is_none()
        && ordinal.len() == 1
        && ordinal.starts_with(|c: char| c.is_ascii_alphanumeric())
        && is_note_section_label(title)
}

fn notes_document(doc: &Document<'_>) -> bool {
    doc.descendants()
        .find(|n| n.has_tag_name("title"))
        .is_some_and(|node| is_notes_title(&node_text(node)))
        || doc
            .descendants()
            .find(|n| matches!(n.tag_name().name(), "h1" | "h2" | "h3"))
            .is_some_and(|node| is_notes_title(&node_text(node)))
}

fn is_note_start(dest: Node<'_, '_>) -> bool {
    if page_markers::is_marker(dest)
        || dest
            .ancestors()
            .any(|n| n.has_tag_name("nav") || n.has_tag_name("table"))
    {
        return false;
    }
    let Some(p) = dest.ancestors().find(|n| {
        n.has_tag_name("p") || n.has_tag_name("li") || is_semantic_footnote_definition(*n)
    }) else {
        return false;
    };
    !p.descendants()
        .take_while(|n| *n != dest)
        .any(|n| n.is_text() && n.text().is_some_and(|t| !t.trim().is_empty()))
        && node_text(p).chars().any(char::is_alphabetic)
}

pub(super) fn classify_linked(
    doc: &Document<'_>,
    refs: &[Reference],
    known_notes: bool,
    roles: &mut HashMap<usize, LinkRole>,
) {
    let ids: HashMap<_, _> = doc
        .descendants()
        .filter(Node::is_element)
        .filter_map(|n| node_fragment(n).map(|id| (id, n)))
        .collect();
    let notes = known_notes || notes_document(doc);
    let mut matched = HashMap::new();
    let mut entries = Vec::new();
    for r in refs {
        let Some(&dest) = ids.get(r.fragment.as_str()) else {
            continue;
        };
        let semantic = dest.ancestors().any(is_semantic_footnote_definition);
        if let Marker::Number(number) = r.marker {
            if let Some(p) = definition(dest, number) {
                matched.insert(p.id(), number);
                entries.push((r, number, semantic, p));
            }
        } else if (notes || semantic) && is_note_start(dest) {
            roles.entry(r.offset).or_insert(LinkRole::FootnoteReference);
        }
    }
    for (r, number, semantic, p) in entries {
        // An isolated number in another chapter isn't sufficient. Require
        // a notes section or independently matched adjacent entries.
        let adjacent = |node: Option<Node<'_, '_>>, number| {
            node.is_some_and(|n| matched.get(&n.id()) == Some(&number))
        };
        if notes
            || semantic
            || adjacent(p.prev_sibling_element(), number - 1)
            || adjacent(p.next_sibling_element(), number + 1)
        {
            roles.entry(r.offset).or_insert(LinkRole::FootnoteReference);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str, hints: SectionParseHints<'_>) -> Section {
        let item = SpineItem {
            id: SpineItemId::new("part").unwrap(),
            href: PublicationUrl::parse("OPS/part.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: vec![],
        };
        parse_section_with_hints_and_image_classifier(
            &format!("<html><body>{body}</body></html>"),
            &item,
            |_| None,
            |_| false,
            hints,
        )
        .unwrap()
    }

    fn references(section: &Section) -> Vec<&str> {
        section
            .blocks
            .iter()
            .flat_map(Block::text_blocks)
            .flat_map(|t| t.content.iter().flat_map(Inline::text_runs))
            .filter(|r| r.style.link_role == LinkRole::FootnoteReference)
            .map(|r| r.link.as_ref().unwrap().fragment().unwrap())
            .collect()
    }

    #[test]
    fn symbols_require_a_note_destination_and_allow_body_lists() {
        let load = |url: &PublicationUrl| {
            let title = if url.path() == "OPS/notes" {
                "Appendix C. NOTES"
            } else {
                "Notes on the translation"
            };
            Some(format!(
                "<html><head><title>{title}</title></head><body>
                 <p><a id='one'/>First note.</p><p>Other <a id='mid'/> prose.</p>
                 <ul><li><p><a id='two'/>Second.</p></li></ul>
                 <p><a id='empty'/></p><p><span role='doc-pagebreak' id='page'/>Page.</p>
                 </body></html>"
            ))
        };
        let section = parse(
            "<p>A<a href='notes#one'>*</a>, B<a href='notes#two'>*</a>.
             Not notes <a href='other#one'>*</a>, <a href='notes#mid'>*</a>,
             <a href='notes#empty'>*</a>, <a href='notes#page'>*</a>, <a href='notes#missing'>*</a>.</p>
             <ul><li><p>Listed <a href='notes#two'>*</a></p></li></ul>",
            SectionParseHints {linked_footnote_document:Some(&load),..Default::default()},
        );
        assert_eq!(references(&section), ["one", "two", "two"]);
    }

    #[test]
    fn table_legend_requires_a_matching_backlink_in_the_same_table() {
        let section = parse(
            "<table><tr><td>Value<a id='r'/><a href='#n'>*</a></td>
             <td><a href='#n'>*</a> Value</td>
             <td>Wrong symbol<a href='#n'>†</a></td>
             <td>Not reciprocal<a href='#no'>*</a></td></tr></table>
             <p><a id='n'/><a href='#r'>*</a> Definition.</p>
             <p id='no'>Ordinary text.</p>
             <table><tr><td><a href='#n'>*</a></td><td>Different table</td></tr></table>
             <p>Outside<a href='#n'>*</a></p>",
            Default::default(),
        );
        assert_eq!(references(&section), ["n", "n"]);
        assert_eq!(
            section
                .blocks
                .iter()
                .filter(|b| b.is_footnote_definition())
                .count(),
            1
        );
    }

    #[test]
    fn paragraph_symbols_work_with_reciprocal_anchors() {
        let section = parse(
            "<p>Text<a href='#a' id='r'>¶</a> and more<a href='#b' id='s'>¶¶</a>.</p>
             <p><span><a href='#r' id='a'>¶</a></span> A note.</p>
             <p><a href='#s' id='b'>¶¶</a> Another note.</p>",
            Default::default(),
        );
        assert_eq!(references(&section), ["a", "b"]);
    }
    #[test]
    fn matches_unstyled_labels_before_and_after_empty_anchors() {
        let section = parse(
            "<p>First<a href='#a'>1</a>, second<a href='#b'>[2]</a>, third<a href='#c'>③</a>.</p>
            <p><span>1.</span> <a id='a'/>One.</p>
            <p id='b'>2、第二条。</p>
            <p><a id='c'/>[3] Three.</p><p>Following prose.</p>",
            Default::default(),
        );
        assert_eq!(references(&section), ["a", "b", "c"]);
        assert_eq!(
            section
                .blocks
                .iter()
                .filter(|b| matches!(b, Block::Note(_)))
                .count(),
            3
        );
        assert_eq!(section.anchors.len(), 3);
        assert!(matches!(section.blocks.last(), Some(Block::Text(_))));
    }

    #[test]
    fn ignores_navigation_equations_and_coincidental_digits() {
        let section = parse(
            "<p>Text <a href='#a'>1</a> <a href='#b'>1</a> <a href='#c'>1</a>
           <a href='#d'>1</a> <a href='#e'>1</a> <a href='#f'>1</a> <a href='#g'>1</a>
           <a href='#h'>1</a> <a href='#i'>1</a> <a href='#j'>1</a></p>
           <h2 id='a'>1. Chapter</h2><p id='b'>11. Wrong number</p>
           <p id='c'>1.2 Section</p><p id='d'>1</p><p id='e'>1. <math><mi>x</mi></math></p>
           <p>1. A sentence <a id='f'/>with a later anchor.</p>
           <ol><li><p id='g'>1. A list.</p></li></ol>
           <p><span id='h' role='doc-pagebreak'>1</span> More text.</p>
           <p id='i'>1. TOC item</p><p id='j'>1. = 234</p>
           <p><a href='#k'>1</a></p><p id='k'>1. Standalone navigation.</p>
           <nav><p>Link<a href='#k'>1</a></p></nav>",
            SectionParseHints {
                heading_targets: &[PublicationUrl::parse("OPS/part.xhtml#i").unwrap()],
                ..Default::default()
            },
        );
        assert!(references(&section).is_empty());
    }

    #[test]
    fn preserves_existing_superscripts_and_reciprocal_links() {
        let section = parse(
            "<p>Text <sup><a href='#a'>1</a></sup> and <a href='#b'><sup>2</sup></a>
            and <a id='ref' href='#c'>3</a>.</p>
            <p id='a'>1. One</p><p id='b'>2. Two</p>
            <p id='c'><a href='#ref'>3</a> Three</p>",
            Default::default(),
        );
        assert_eq!(references(&section), ["c"]);
    }

    #[test]
    fn linked_numbers_need_note_context_or_a_confirmed_sequence() {
        let calls = std::cell::Cell::new(0);
        let load = |url: &PublicationUrl| {
            calls.set(calls.get() + 1);
            let body = match url.path() {
                "OPS/a" => "<p id='a'>1. Ordinary item.</p>",
                "OPS/b" => "<h1>Notes</h1><p id='b'>1. Note.</p><p id='x'>9. Wrong.</p>",
                "OPS/c" => "<p id='c'>[2] Two.</p><p id='d'>[3] Three.</p><p id='e'>5. Alone.</p>",
                "OPS/d" => "<p id='f'>4. Four.</p>",
                _ => panic!(),
            };
            Some(format!("<html><body>{body}</body></html>"))
        };
        let hints = SectionParseHints {
            linked_footnote_document: Some(&load),
            note_documents: Some(&HashSet::from(["OPS/d".into()])),
            ..Default::default()
        };
        let section = parse(
            "<p>Text <a href='a#a'>1</a>, <a href='b#b'>1</a>, <a href='b#x'>1</a>,
              <a href='c#c'>②</a>, <a href='c#d'>[3]</a>, <a href='c#e'>5</a>, <a href='d#f'>4</a>.</p>",
            hints,
        );
        assert_eq!(references(&section), ["b", "c", "d", "f"]);
        assert_eq!(calls.get(), 4);
    }
}
