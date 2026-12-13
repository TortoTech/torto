//! Preserve an authored figure's structured body and explicit source paragraphs.
use super::*;
use rebook_publication::media_references::{self, MediaKind};

// A code element covering a whole paragraph is a classification candidate.
// A code span alongside prose must never change the paragraph's role.
pub(super) fn code_paragraph(node: Node<'_, '_>) -> bool {
    if !matches!(node.tag_name().name(), "p" | "div") {
        return false;
    }
    let mut children = visible_children(node);
    children
        .next()
        .is_some_and(|n| n.has_tag_name("code") && node_has_visible_text(n))
        && children.next().is_none()
}

fn visible_children<'a, 'input>(node: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children().filter(|n| {
        n.is_text() && n.text().is_some_and(|s| !s.trim().is_empty())
            || n.is_element()
                && !(n.has_tag_name("a") && !node_has_visible_text(*n) && !has_descendant_image(*n))
    })
}

fn excerpt_body(mut node: Node<'_, '_>) -> bool {
    // Only unwrap containers that have no intervening content.
    while node.has_tag_name("div") {
        let mut children = visible_children(node);
        let Some(child) = children.next() else {
            return false;
        };
        if children.next().is_some() {
            return false;
        }
        node = child;
    }
    (matches!(node.tag_name().name(), "pre" | "blockquote" | "code") && node_has_visible_text(node))
        || code_paragraph(node)
}

fn excerpt_pair(caption: Node<'_, '_>, content: Node<'_, '_>) -> bool {
    // Avoid scanning two ordinary paragraphs for a numbered label.
    match content.tag_name().name() {
        "p" => code_paragraph(content) && excerpt_caption(caption),
        "pre" | "blockquote" | "code" | "div" => excerpt_caption(caption) && excerpt_body(content),
        _ => false,
    }
}

fn excerpt_caption(node: Node<'_, '_>) -> bool {
    if node.has_tag_name("figcaption") {
        return true;
    }
    if !node.has_tag_name("p") || has_descendant_image(node) {
        return false;
    }
    let value = node_text(node);
    let Some(end) = media_references::excerpt_label_end(&value) else {
        return false;
    };
    let suffix = &value[end..];
    let title = suffix.trim_start();
    if title.is_empty() || title.starts_with([':', '：', '.', '—', '–', '-']) {
        return true;
    }
    // "Listing 1.2 shows ..." and "代码清单1.2中的 ..." refer to an
    // example in surrounding prose, even if the example happens to follow.
    if suffix == title {
        return false;
    }
    let lower = title.to_ascii_lowercase();
    ![
        "is ",
        "was ",
        "in ",
        "contains ",
        "demonstrates ",
        "describes ",
        "uses ",
        "gives ",
        "presents ",
        "provides ",
        "has ",
        "can ",
        "中的",
        "中所",
        "给出",
        "说明了",
    ]
    .iter()
    .any(|cue| lower.starts_with(cue))
        && caption_title_suffix(title)
}

fn source_text(text: &str) -> bool {
    rebook_publication::media_notes::is_annotation(text)
}

pub(super) fn annotation_kind(text: &TextBlock) -> TextBlockKind {
    let value: String = text
        .content
        .iter()
        .flat_map(Inline::text_runs)
        .map(|run| run.text.as_str())
        .collect();
    if source_text(&value) {
        TextBlockKind::QuoteAttribution
    } else {
        TextBlockKind::Caption
    }
}

fn normalize_image_figure(figure: &mut FigureBlock) {
    if !figure.body.iter().any(|b| matches!(b, Block::Image(_)))
        || !figure.body.iter().all(|b| matches!(b, Block::Image(_))
            || matches!(b, Block::Text(t) if matches!(t.kind,
                TextBlockKind::Paragraph | TextBlockKind::Caption | TextBlockKind::QuoteAttribution)))
    { return; }
    for text in figure.body.iter_mut().flat_map(Block::text_blocks_mut) {
        let value: String = text
            .content
            .iter()
            .flat_map(Inline::text_runs)
            .map(|r| r.text.as_str())
            .collect();
        let title = !source_text(&value)
            && (text.kind == TextBlockKind::Caption
                || numbered_caption_text(&value)
                || media_references::caption_label(&value)
                    .is_some_and(|label| label.key.kind == MediaKind::Figure));
        text.kind = if title {
            TextBlockKind::Caption
        } else {
            TextBlockKind::QuoteAttribution
        };
        if !title && !source_text(&value) {
            // Only unified presentation consults this hint; authored
            // alignment/size/weight remain intact in book style.
            text.style.authored_alignment = Some(TextAlignment::Start);
        }
    }
    // A pure image with leading/trailing text uses the normal figure
    // renderer, without the panel padding reserved for live text/code.
    let first = figure
        .body
        .iter()
        .position(|b| matches!(b, Block::Image(_)));
    let last = figure
        .body
        .iter()
        .rposition(|b| matches!(b, Block::Image(_)));
    if let (Some(first), Some(last)) = (first, last)
        && figure
            .body
            .iter()
            .all(|b| matches!(b, Block::Image(_) | Block::Text(_)))
        && figure.body[first..=last]
            .iter()
            .all(|b| matches!(b, Block::Image(_)))
    {
        let captions = figure.body.len() - (last - first + 1);
        figure.caption_position = if first == 0 {
            CaptionPosition::After
        } else if first == captions {
            CaptionPosition::Before
        } else {
            CaptionPosition::Split(first)
        };
        for block in std::mem::take(&mut figure.body) {
            match block {
                Block::Image(image) => figure.images.push(image),
                Block::Text(text) => figure.captions.push(text),
                _ => unreachable!(),
            }
        }
    }
}

impl ReadingIrParser<'_> {
    /// A small, authored image wrapper is stronger evidence than adjacency.
    /// Do not promote chapter wrappers or scan unbounded descendant trees.
    pub(super) fn try_parse_media_container(
        &mut self,
        node: Node<'_, '_>,
    ) -> Result<bool, HtmlError> {
        if self.inside_quote
            || self.inside_note_definition
            || self.inside_nested_media
            || !matches!(node.tag_name().name(), "div" | "aside" | "section")
        {
            return Ok(false);
        }
        let children = node.children().filter(Node::is_element).take(13).count();
        if !(2..=12).contains(&children) {
            return Ok(false);
        }
        let descendants = node
            .descendants()
            .filter(Node::is_element)
            .take(257)
            .collect::<Vec<_>>();
        if descendants.len() > 256
            || media_semantics::protected(node, &self.heading_fragments)
            || descendants.iter().any(|n| {
                matches!(
                    n.tag_name().name(),
                    "table" | "figure" | "pre" | "math" | "ul" | "ol" | "blockquote" | "nav"
                ) || self.styles.visually_hidden(*n)
                    || self
                        .footnote_links
                        .get(&n.range().start)
                        .is_some_and(|r| *r != LinkRole::Normal)
            })
        {
            return Ok(false);
        }
        let images = descendants
            .iter()
            .filter(|n| matches!(n.tag_name().name(), "img" | "image"))
            .count();
        if !(1..=8).contains(&images) {
            return Ok(false);
        }
        let first_image = descendants
            .iter()
            .find(|n| matches!(n.tag_name().name(), "img" | "image"))
            .unwrap()
            .range()
            .start;
        let mut paragraphs = 0;
        let mut labels = 0;
        let mut total = 0;
        for paragraph in descendants.iter().copied().filter(|n| {
            matches!(n.tag_name().name(), "p" | "figcaption" | "div")
                && !n
                    .descendants()
                    .skip(1)
                    .any(|c| c.is_element() && is_block_boundary(c.tag_name().name()))
                && node_has_visible_text(*n)
        }) {
            // Mixed prose and an inline image are not a standalone figure.
            if has_descendant_image(paragraph) {
                return Ok(false);
            }
            let value: String = paragraph
                .descendants()
                .filter(Node::is_text)
                .filter_map(|n| n.text())
                .flat_map(str::chars)
                .take(513)
                .collect();
            let length = value.chars().count();
            total += length;
            paragraphs += 1;
            if length > 512 || total > 2048 || paragraphs > 8 {
                return Ok(false);
            }
            if paragraph.range().start < first_image
                && !numbered_caption_text(&value)
                && !source_text(&value)
                && !paragraph.has_tag_name("figcaption")
                && !has_caption_semantic_attribute(paragraph)
            {
                return Ok(false);
            }
            let is_after_image_figure_label = paragraph.range().start > first_image
                && media_references::caption_label(&value)
                    .is_some_and(|label| label.key.kind == MediaKind::Figure);
            if numbered_caption_text(&value)
                || is_after_image_figure_label
                || paragraph.has_tag_name("figcaption")
                || has_caption_semantic_attribute(paragraph)
            {
                labels += 1;
            }
        }
        if paragraphs == 0 || labels != 1 {
            return Ok(false);
        }
        self.parse_structured_figure(node)?;
        Ok(true)
    }

    pub(super) fn parse_structured_figure(&mut self, node: Node<'_, '_>) -> Result<(), HtmlError> {
        let start = self.blocks.len();
        if node
            .children()
            .any(|child| child.is_text() && child.text().is_some_and(|s| !s.trim().is_empty()))
        {
            self.parse_block_container(node)?;
            self.finish_structured_figure(start, node);
            return Ok(());
        }
        let mut visible = visible_children(node);
        let pair = match (visible.next(), visible.next(), visible.next()) {
            (Some(a), Some(b), None) if excerpt_pair(a, b) => Some(a),
            (Some(a), Some(b), None) if excerpt_pair(b, a) => Some(b),
            _ => None,
        };
        for child in node.children().filter(Node::is_element) {
            let child_start = self.blocks.len();
            self.parse_node(child)?;
            let caption = child.has_tag_name("figcaption") || Some(child) == pair;
            let source = source_text(&node_text(child));
            if caption || source {
                for text in self.blocks[child_start..]
                    .iter_mut()
                    .flat_map(Block::text_blocks_mut)
                {
                    text.kind = if source {
                        TextBlockKind::QuoteAttribution
                    } else {
                        annotation_kind(text)
                    };
                }
            }
        }
        self.finish_structured_figure(start, node);
        Ok(())
    }

    fn finish_structured_figure(&mut self, start: usize, node: Node<'_, '_>) {
        let body = self.blocks.split_off(start);
        if body.is_empty() {
            return;
        }
        let source = combined_block_source(&body);
        let caption_position = if matches!(body.first(), Some(Block::Text(text)) if text.kind == TextBlockKind::Caption)
        {
            CaptionPosition::Before
        } else {
            CaptionPosition::After
        };
        let mut figure = FigureBlock {
            body,
            images: Vec::new(),
            captions: Vec::new(),
            caption_position,
            style: self.styles.block_style(node, BlockStyle::default()),
            source,
        };
        normalize_image_figure(&mut figure);
        self.blocks.push(Block::Figure(figure));
    }

    pub(super) fn try_parse_text_figure(
        &mut self,
        nodes: &[Node<'_, '_>],
    ) -> Result<Option<usize>, HtmlError> {
        fn label(node: Node<'_, '_>) -> bool {
            if !node.is_element() || !matches!(node.tag_name().name(), "p" | "figcaption") {
                return false;
            }
            // Reject ordinary prose before allocating/scanning the whole paragraph.
            let initial = node
                .descendants()
                .filter(Node::is_text)
                .filter_map(|node| node.text())
                .flat_map(str::chars)
                .find(|ch| !ch.is_whitespace());
            if !matches!(initial, Some('f' | 'F' | '图' | '圖' | '插')) {
                return false;
            }
            let text = node_text(node);
            numbered_caption_text(&text)
        }
        fn body(node: Node<'_, '_>) -> bool {
            node.is_element()
                && matches!(
                    node.tag_name().name(),
                    "div" | "aside" | "section" | "ul" | "ol" | "table" | "pre"
                )
                && !is_semantic_footnote_definition(node)
        }
        let Some(&first) = nodes.first() else {
            return Ok(None);
        };
        // A caption is consumed with its following body before that body gets a
        // chance to claim the next figure's caption. After-caption sequences
        // still work when parsing begins at the body.
        let caption_first = label(first);
        if !caption_first
            && !body(first)
            && !matches!(
                first.tag_name().name(),
                "p" | "blockquote" | "code" | "figcaption"
            )
        {
            return Ok(None);
        }
        let Some((at, next)) = nodes.iter().copied().enumerate().skip(1).find(|(_, node)| {
            if node.is_text() {
                return node.text().is_some_and(|text| !text.trim().is_empty());
            }
            node.is_element()
                && !(matches!(node.tag_name().name(), "a" | "span")
                    && !node_has_visible_text(*node)
                    && !has_descendant_image(*node))
        }) else {
            return Ok(None);
        };
        let (content, caption, excerpt) = if caption_first && body(next) {
            (next, first, false)
        } else if !caption_first && body(first) && label(next) {
            (first, next, false)
        } else if excerpt_pair(first, next) {
            (next, first, true)
        } else if excerpt_pair(next, first) {
            (first, next, true)
        } else {
            return Ok(None);
        };
        if self
            .heading_fragments
            .contains(node_fragment(caption).unwrap_or(""))
        {
            return Ok(None);
        }
        // The adjacent caption qualifies the candidate before scanning its tree.
        if (!excerpt && has_descendant_image(content))
            || is_semantic_footnote_definition(content)
            || is_semantic_footnote_definition(caption)
            || self.styles.visually_hidden(content)
            || self.styles.visually_hidden(caption)
            || content.descendants().any(|node| {
                node.is_element()
                    && matches!(
                        node.tag_name().name(),
                        "figure" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                    )
            })
        {
            return Ok(None);
        }
        let start = self.blocks.len();
        for node in nodes[..=at].iter().copied().filter(Node::is_element) {
            let child_start = self.blocks.len();
            if excerpt && node == caption && node.has_tag_name("p") {
                self.queue_node_anchors(node);
                let style = self.styles.block_style(node, BlockStyle::default());
                self.push_text_block(node, TextBlockKind::Caption, style)?;
                continue;
            }
            self.parse_node(node)?;
            if node == caption {
                for text in self.blocks[child_start..]
                    .iter_mut()
                    .flat_map(Block::text_blocks_mut)
                {
                    text.kind = TextBlockKind::Caption;
                }
            }
        }
        self.finish_structured_figure(start, content);
        Ok(Some(at + 1))
    }
}

pub(super) fn attach_sources(blocks: &mut Vec<Block>) {
    let mut result = Vec::with_capacity(blocks.len());
    for mut block in std::mem::take(blocks) {
        match &mut block {
            Block::Figure(figure) => attach_sources(&mut figure.body),
            Block::Note(note) => attach_sources(&mut note.blocks),
            _ => {}
        }
        block = promote_caption_rasters(block);
        // Some publishers put the numbered caption before a separate figure,
        // or put a hidden note definition between an image and its caption.
        // Only cross note definitions; ordinary prose is a hard boundary.
        let previous = result.iter().rposition(|block| {
            !matches!(block,
            Block::Note(note) if note.kind == NoteBlockKind::Definition)
        });
        if matches!(&block, Block::Figure(_))
            && accepts_caption(&block)
            && previous == result.len().checked_sub(1)
            && matches!(result.last(), Some(Block::Text(text)) if numbered_caption(text))
        {
            let Block::Text(mut caption) = result.pop().unwrap() else {
                unreachable!()
            };
            caption.kind = TextBlockKind::Caption;
            block = with_caption(block, caption, true);
        } else if let Block::Text(text) = &block
            && numbered_caption(text)
            && let Some(index) = previous
            && index + 1 < result.len()
            && accepts_caption(&result[index])
        {
            let mut caption = text.clone();
            caption.kind = TextBlockKind::Caption;
            let media = result.remove(index);
            result.insert(index, with_caption(media, caption, false));
            continue;
        }
        if let Block::Text(mut text) = block {
            if annotation_kind(&text) == TextBlockKind::QuoteAttribution {
                if matches!(result.last(), Some(Block::Text(t)) if t.kind == TextBlockKind::Caption)
                {
                    let mut start = result.len() - 1;
                    while start > 0 && matches!(result[start - 1], Block::Image(_)) {
                        start -= 1;
                    }
                    if start < result.len() - 1 {
                        let group = result.split_off(start);
                        result.extend(nested_media::group_images_and_captions(
                            group,
                            BlockStyle::default(),
                        ));
                    }
                }
                if let Some(Block::Figure(figure)) = result.last_mut() {
                    text.kind = TextBlockKind::QuoteAttribution;
                    if let (Some(outer), Some(source)) = (&mut figure.source, &text.source) {
                        outer.end = source.end.clone();
                    }
                    if figure.body.is_empty() {
                        if figure.caption_position == CaptionPosition::Before {
                            figure.caption_position = CaptionPosition::Split(figure.captions.len());
                        }
                        figure.captions.push(text);
                    } else {
                        figure.body.push(Block::Text(text));
                    }
                    continue;
                }
                if matches!(text.kind, TextBlockKind::Paragraph | TextBlockKind::QuoteAttribution)
                    && let Some(Block::Table(table)) = result.last_mut()
                {
                    // A table wrapper may end before its authored source.
                    // Keep this trailing note with that grid, just as when
                    // both are siblings inside the wrapper.
                    table.after.push(text);
                    continue;
                }
            }
            result.push(Block::Text(text));
        } else {
            result.push(block);
        }
    }
    *blocks = result;
}

fn promote_caption_rasters(block: Block) -> Block {
    let Block::Text(mut caption) = block else {
        return block;
    };
    if !numbered_caption(&caption) {
        return Block::Text(caption);
    }
    let mut images = Vec::new();
    let mut offset = 0;
    for inline in &mut caption.content {
        if let Inline::Image(run) = inline
            && run.intrinsic_sizing
            && matches!(
                run.image.alt.trim().to_ascii_lowercase().as_str(),
                "figure" | "图" | "圖" | "插图"
            )
        {
            let mut image = run.image.clone();
            image.source = caption.source.as_ref().map(|source| {
                let mut start = source.start.clone();
                start.text_offset += offset;
                SourceRange {
                    start: start.clone(),
                    end: start,
                }
            });
            images.push(image);
            // Keep the original inline slot and all following text offsets.
            *inline = Inline::Text(TextRun {
                text: String::new(),
                style: Default::default(),
                link: None,
            });
        }
        offset += inline
            .text_runs()
            .iter()
            .map(|run| run.text.chars().count() as u64)
            .sum::<u64>();
    }
    if images.is_empty() {
        return Block::Text(caption);
    }
    caption.kind = TextBlockKind::Caption;
    Block::Figure(FigureBlock {
        source: caption.source.clone(),
        images,
        captions: vec![caption],
        body: vec![],
        caption_position: CaptionPosition::After,
        style: BlockStyle::default(),
    })
}

fn numbered_caption(text: &TextBlock) -> bool {
    if !matches!(text.kind, TextBlockKind::Paragraph | TextBlockKind::Caption) {
        return false;
    }
    let initial = text
        .content
        .iter()
        .flat_map(Inline::text_runs)
        .flat_map(|run| run.text.chars())
        .find(|ch| !ch.is_whitespace());
    if !matches!(
        initial,
        Some('f' | 'F' | '图' | '圖' | '插' | '▲' | '△' | '◆' | '◇')
    ) {
        return false;
    }
    let value: String = text
        .content
        .iter()
        .flat_map(Inline::text_runs)
        .filter(|run| run.style.link_role != LinkRole::FootnoteReference)
        .map(|run| run.text.as_str())
        .collect();
    numbered_caption_text(&value)
}

pub(super) fn numbered_caption_text(value: &str) -> bool {
    let Some(label) = media_references::caption_label(value) else {
        return false;
    };
    if label.key.kind != MediaKind::Figure {
        return false;
    }
    let after = value.get(label.range.end..).unwrap_or("");
    let trimmed = after.trim_start();
    // An explicit caption separator after the figure number rules out prose sentences.
    if trimmed.starts_with([':', '：', '.', '—', '–', '-']) {
        return true;
    }
    caption_title_suffix(trimmed)
}

fn caption_title_suffix(trimmed: &str) -> bool {
    let lower = trimmed.to_lowercase();
    !["shows ", "illustrates ", "depicts ", "所示", "展示了"]
        .iter()
        .any(|cue| lower.starts_with(cue) || lower.contains(&format!(" {cue}")))
}

fn accepts_caption(block: &Block) -> bool {
    match block {
        Block::Image(_) => true,
        Block::Figure(figure) => figure.caption_blocks().next().is_none(),
        _ => false,
    }
}

fn with_caption(block: Block, caption: TextBlock, before: bool) -> Block {
    let mut figure = match block {
        Block::Figure(figure) => figure,
        Block::Image(image) => FigureBlock {
            source: image.source.clone(),
            images: vec![image],
            body: vec![],
            captions: vec![],
            caption_position: CaptionPosition::After,
            style: BlockStyle::default(),
        },
        _ => unreachable!(),
    };
    if let (Some(outer), Some(source)) = (&mut figure.source, &caption.source) {
        if before {
            outer.start = source.start.clone();
        } else {
            outer.end = source.end.clone();
        }
    }
    if before {
        if figure.body.is_empty() {
            figure.caption_position = if figure.captions.is_empty() {
                CaptionPosition::Before
            } else {
                CaptionPosition::Split(1)
            };
            figure.captions.insert(0, caption);
        } else {
            figure.body.insert(0, Block::Text(caption));
            figure.caption_position = CaptionPosition::Before;
        }
    } else if figure.body.is_empty() {
        figure.captions.push(caption);
    } else {
        figure.body.push(Block::Text(caption));
    }
    Block::Figure(figure)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(body: &str) -> Section {
        let descriptor = SpineItem {
            id: SpineItemId::new("chapter").unwrap(),
            href: PublicationUrl::parse("chapter.xhtml").unwrap(),
            media_type: "application/xhtml+xml".into(),
            linear: true,
            properties: vec![],
        };
        parse_section(
            &format!("<html><body>{body}</body></html>"),
            &descriptor,
            |_| None,
        )
        .unwrap()
    }
    fn plain(t: &TextBlock) -> String {
        t.content
            .iter()
            .flat_map(Inline::text_runs)
            .map(|r| r.text.as_str())
            .collect()
    }

    #[test]
    fn excerpt_titles_preserve_anchors_and_never_confirm_code() {
        for title in [
            "Listing 1.2 Binary representation in Java",
            "Code snippet 3: A program",
            "Program 2",
            "代码清单1.2：示例",
            "Example\u{a0}2-1.\u{a0}Data",
            "Code Listing 3-1",
        ] {
            let s = parse(&format!(
                "<p><a id='title'/>{title}</p><a id='body'/><div><pre class='programlisting' data-type='programlisting'><code>  one\n    two</code></pre></div>"
            ));
            let [Block::Figure(f)] = s.blocks.as_slice() else {
                panic!("{title}: {:?}", s.blocks)
            };
            assert_eq!(f.caption_position, CaptionPosition::Before);
            let [Block::Text(c), Block::Text(t)] = f.body.as_slice() else {
                panic!()
            };
            assert_eq!(c.kind, TextBlockKind::Caption);
            assert_eq!(t.kind, TextBlockKind::Preformatted);
            assert!(c.style.code_role.is_none() && t.style.code_role.is_none());
            assert_eq!(s.anchors.len(), 2);
            assert!(plain(t).contains("    two"));
        }
    }

    #[test]
    fn excerpt_titles_and_credits_keep_their_own_roles() {
        let s = parse(
            "<blockquote><p>A thought.</p><cite>Someone</cite></blockquote><p>Excerpt 2.3 The passage</p>",
        );
        let [Block::Figure(f)] = s.blocks.as_slice() else {
            panic!("{:?}", s.blocks)
        };
        assert_eq!(f.caption_position, CaptionPosition::After);
        assert!(matches!(f.body.as_slice(),[Block::Quote(q), Block::Text(c)]
            if q.attribution.as_ref().unwrap().kind == TextBlockKind::QuoteAttribution
            && c.kind == TextBlockKind::Caption));
        let s = parse("<figure><p>Listing 2</p><pre>abc</pre></figure>");
        assert!(
            matches!(s.blocks.as_slice(), [Block::Figure(f)] if f.body.len() == 2
            && f.caption_blocks().count() == 1)
        );
        let s = parse("<blockquote><pre>    hello\n  there</pre></blockquote>");
        assert!(
            matches!(&s.blocks[0],Block::Quote(q) if q.body[0].kind == TextBlockKind::Preformatted
            && q.body[0].style.code_role.is_none() && plain(&q.body[0]).contains("  there"))
        );
    }

    #[test]
    fn excerpt_labels_do_not_capture_prose_or_inline_code() {
        for html in [
            "<p>Listing 1.2 shows the answer.</p><pre>x</pre>",
            "<p>代码清单1.2中的代码</p><pre>x</pre>",
            "<p>Program 3</p><p>Call <code>run()</code> here.</p><pre>x</pre>",
            "<p>Example 2</p><hr/><blockquote>x</blockquote>",
            "<p>Example 2</p><div><p>Intro</p><pre>x</pre></div>",
            "<p>Listing 1</p><p>Ordinary text</p><pre>x</pre>",
        ] {
            assert!(
                parse(html)
                    .blocks
                    .iter()
                    .all(|b| !matches!(b, Block::Figure(_))),
                "{html}"
            );
        }
        let p = parse("<p><code>A caption or code</code></p><p>Call <code>x</code> here</p>");
        assert!(
            matches!(p.blocks.as_slice(), [Block::Text(a), Block::Text(b)]
            if a.kind == TextBlockKind::Paragraph && a.style.code_role == Some(rebook_publication::CodeRole::Candidate)
            && b.kind == TextBlockKind::Paragraph && b.style.code_role.is_none())
        );
        let s = parse(
            "<p>Listing 1</p><p><code>x()</code></p><p>Text <code>x</code></p><pre>hello</pre><p>Listing 2</p>",
        );
        assert!(
            matches!(s.blocks.as_slice(),[Block::Figure(first),Block::Text(t),Block::Figure(last)]
            if first.caption_position == CaptionPosition::Before && last.caption_position == CaptionPosition::After
            && t.kind == TextBlockKind::Paragraph)
        );
    }

    #[test]
    fn numbered_heading_beside_figure_image_is_a_caption_not_a_heading() {
        let section = parse(
            "<style>div.figure h6 {font-weight:normal; font-style:italic}</style><figure><div class='figure'><img src='chart.png'/><h6 id='caption'><span>Figure 2-1. </span>Binary search</h6></div></figure><h6 id='heading'>A real subsection</h6>",
        );
        let Block::Figure(figure) = &section.blocks[0] else {
            panic!("figure");
        };
        assert_eq!(figure.images.len(), 1);
        assert!(figure.body.is_empty());
        let caption = &figure.captions[0];
        assert_eq!(caption.kind, TextBlockKind::Caption);
        assert!(
            caption
                .content
                .iter()
                .flat_map(Inline::text_runs)
                .all(|r| !r.style.bold && r.style.italic)
        );
        assert_eq!(caption.source.as_ref().unwrap().start.node, "n1");
        assert!(
            section
                .anchors
                .iter()
                .any(|a| a.fragment == "caption" && a.source.node == "n1")
        );
        assert!(
            matches!(&section.blocks[1], Block::Text(text) if text.kind == TextBlockKind::Heading(6))
        );
    }

    #[test]
    fn table_descendant_weight_override_keeps_headers_and_inline_emphasis() {
        let section = parse(
            "<style>figure {font-weight:bold} table p {font-weight:normal}</style><figure><figcaption>Figure 5.1 Example</figcaption><p>Explanation</p><table><tr><th><p>Header</p></th><td><p><em>x</em> + <strong>important</strong></p></td></tr></table></figure>",
        );
        let Block::Figure(figure) = &section.blocks[0] else {
            panic!();
        };
        let table = figure
            .body
            .iter()
            .find_map(|b| {
                if let Block::Table(t) = b {
                    Some(t)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(table.rows[0].cells[0].header);
        assert!(
            table.rows[0].cells[0]
                .text
                .content
                .iter()
                .flat_map(Inline::text_runs)
                .all(|r| !r.style.bold)
        );
        let runs: Vec<_> = table.rows[0].cells[1]
            .text
            .content
            .iter()
            .flat_map(Inline::text_runs)
            .collect();
        assert!(
            runs.iter()
                .any(|r| r.text == "x" && r.style.emphasis && !r.style.bold)
        );
        assert!(runs.iter().any(|r| r.text == "important" && r.style.bold));
    }

    #[test]
    fn consecutive_preceding_captions_belong_to_the_following_body() {
        let chinese = parse("<p>插图 1 示例</p><div><p>示例正文。</p></div>");
        assert!(matches!(chinese.blocks.as_slice(), [Block::Figure(_)]));
        let section = parse(
            "<p id='c1'>Figure 4.1 Fruit</p><span id='page'/><div><ul><li><p>stone fruit</p></li></ul></div><p id='c2'>Figure 4.2 Equations</p><div><ol><li><p>Solve x</p></li></ol></div><p id='c3'>Figure 4.3 Clouds</p><div><ol><li><p>What are clouds?</p></li></ol></div><p>Next prose.</p>",
        );
        assert_eq!(section.blocks.len(), 4);
        for (index, (number, own, other)) in [
            ("4.1", "stone fruit", "Solve x"),
            ("4.2", "Solve x", "What are clouds?"),
            ("4.3", "What are clouds?", "stone fruit"),
        ]
        .into_iter()
        .enumerate()
        {
            let Block::Figure(figure) = &section.blocks[index] else {
                panic!("figure {index}")
            };
            assert_eq!(figure.caption_position, CaptionPosition::Before);
            let captions = figure
                .caption_blocks()
                .map(plain)
                .collect::<Vec<_>>()
                .join(" ");
            let body = figure
                .text_blocks()
                .filter(|t| t.kind != TextBlockKind::Caption)
                .map(plain)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(captions.contains(number));
            assert!(body.contains(own));
            assert!(!body.contains(other));
        }
        assert!(section.anchors.iter().any(|a| a.fragment == "page"));
        let after = parse(
            "<div><ul><li><p>First body</p></li></ul></div><p>Figure 1 First</p><div><ol><li><p>Second body</p></li></ol></div><p>Figure 2 Second</p>",
        );
        assert_eq!(after.blocks.len(), 2);
        assert!(after.blocks.iter().all(
            |b| matches!(b, Block::Figure(f) if f.caption_position == CaptionPosition::After)
        ));
    }

    #[test]
    fn text_figure_keeps_lists_counters_anchors_and_outer_annotations() {
        let section = parse(
            "<style>.example{counter-reset:num 5}.alpha{list-style-type:lower-alpha}</style><p>Before.</p><div><p id='intro'>Solve:</p><ol class='example'><li><p>x=2</p></li></ol><ol class='alpha'><li><p>First</p></li><li><p>Second</p></li></ol></div><p id='caption'>Figure 4.3 A nested list</p><p>Source: Authors.</p><p id='after'>After.</p>",
        );
        let [Block::Text(_), Block::Figure(f), Block::Text(after)] = section.blocks.as_slice()
        else {
            panic!("{:?}", section.blocks)
        };
        assert!(f.images.is_empty());
        let texts: Vec<_> = f.text_blocks().collect();
        assert_eq!(
            texts.iter().map(|t| plain(t)).collect::<Vec<_>>(),
            [
                "Solve:",
                "x=2",
                "First",
                "Second",
                "Figure 4.3 A nested list",
                "Source: Authors."
            ]
        );
        assert!(matches!(
            texts[1].kind,
            TextBlockKind::ListItem { ordinal: 6, .. }
        ));
        assert_eq!(
            texts[2].style.list_marker_format,
            Some(rebook_publication::ListMarkerFormat::LowerAlpha)
        );
        assert_eq!(texts[5].kind, TextBlockKind::QuoteAttribution);
        assert_eq!(f.caption_blocks().count(), 2);
        assert_eq!(plain(after), "After.");
        for id in ["intro", "caption", "after"] {
            assert!(section.anchors.iter().any(|a| a.fragment == id));
        }
    }

    #[test]
    fn figure_table_body_is_distinct_from_its_figure_caption() {
        let section = parse(
            "<figure id='f'><table><tr><td id='cell'>A real text cell</td></tr></table><figcaption>Figure 5.1 A tabular example</figcaption><p>Credit: Example.</p></figure><p>Next.</p>",
        );
        let Block::Figure(f) = &section.blocks[0] else {
            panic!("{:?}", section.blocks)
        };
        assert!(matches!(f.body[0], Block::Table(_)));
        assert_eq!(f.text_blocks().count(), 3);
        assert_eq!(f.caption_blocks().count(), 2);
        assert_eq!(
            f.text_blocks().last().unwrap().kind,
            TextBlockKind::QuoteAttribution
        );
    }

    #[test]
    fn sources_attach_only_to_adjacent_media_and_leave_prose_alone() {
        for media in [
            "<figure><img src='a.jpg'/><figcaption>Figure 1 Example</figcaption></figure>",
            "<p><img src='a.jpg'/></p><p>Figure 1 Example</p>",
        ] {
            let section = parse(&format!(
                "{media}<p>Source: A.</p><p>Credits: B.</p><p>Ordinary prose.</p><p>Source: C.</p>"
            ));
            let Block::Figure(f) = &section.blocks[0] else {
                panic!("{:?}", section.blocks)
            };
            assert_eq!(f.captions.len(), 3);
            assert_eq!(f.captions[1].kind, TextBlockKind::QuoteAttribution);
            assert_eq!(section.blocks.len(), 3);
        }
        let section = parse(
            "<div><p>Two paragraphs.</p><p>In a container.</p></div><p>Figure 1 shows a prose reference.</p>",
        );
        assert!(
            section
                .blocks
                .iter()
                .all(|b| !matches!(b, Block::Figure(_)))
        );
    }
}
