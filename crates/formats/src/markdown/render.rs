use std::collections::{HashMap, HashSet};
use std::mem;

use super::{Archive, assets, error, parser};
use crate::FormatError;
use crate::source::{
    SectionContent, SourceBook, SourceResource, SourceSection, SourceTocEntry, escape_attribute,
    escape_text,
};
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, CowStr, Event, Tag, TagEnd, html::push_html};
use rebook_publication::CONTINUATION_SECTION_PROPERTY;

fn link(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if !url.chars().any(char::is_control)
        && (url.starts_with('#')
            || lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("mailto:"))
    {
        format!(r#"<a href="{}">"#, escape_attribute(url))
    } else {
        "<a>".into()
    }
}

// Rebuild a small, inert set of inline and table tags. No style, event,
// embedded document or URL attributes pass through unexamined.
pub(super) fn sanitize(input: &str, mut image: impl FnMut(&str, &str) -> String) -> String {
    use quick_xml::events::Event as Xml;
    let mut reader = quick_xml::Reader::from_str(input);
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut out = String::new();
    let allowed = |tag: &str| {
        matches!(
            tag,
            "a" | "em"
                | "i"
                | "b"
                | "strong"
                | "del"
                | "s"
                | "u"
                | "sub"
                | "sup"
                | "kbd"
                | "code"
                | "pre"
                | "mark"
                | "p"
                | "table"
                | "thead"
                | "tbody"
                | "tr"
                | "th"
                | "td"
                | "blockquote"
                | "ul"
                | "ol"
                | "li"
                | "ruby"
                | "rt"
                | "rp"
                | "details"
                | "summary"
        )
    };
    loop {
        let Ok(event) = reader.read_event() else {
            break;
        };
        let empty = matches!(event, Xml::Empty(_));
        match event {
            Xml::Start(e) | Xml::Empty(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                let attr = |key: &[u8]| {
                    e.html_attributes()
                        .flatten()
                        .find(|a| a.key.as_ref().eq_ignore_ascii_case(key))
                        .and_then(|a| {
                            a.decoded_and_normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )
                            .ok()
                            .map(|v| v.into_owned())
                        })
                        .unwrap_or_default()
                };
                match name.as_str() {
                    "img" => out.push_str(&image(&attr(b"src"), &attr(b"alt"))),
                    "br" | "hr" => out.push_str(&format!("<{name} />")),
                    tag if allowed(tag) => {
                        if tag == "a" {
                            out.push_str(&link(&attr(b"href")));
                        } else {
                            out.push_str(&format!("<{tag}>"));
                        }
                        if empty {
                            out.push_str(&format!("</{tag}>"));
                        }
                    }
                    _ => {}
                }
            }
            Xml::End(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if allowed(&name) {
                    out.push_str(&format!("</{name}>"));
                }
            }
            Xml::Text(t) => out.push_str(&escape_text(&String::from_utf8_lossy(t.as_ref()))),
            Xml::GeneralRef(r) => {
                let entity = format!("&{};", String::from_utf8_lossy(r.as_ref()));
                out.push_str(&escape_text(
                    &quick_xml::escape::unescape(&entity).unwrap_or_default(),
                ));
            }
            Xml::Eof => break,
            _ => {}
        }
    }
    out
}

#[derive(Default)]
struct Media<'a> {
    archive: Option<&'a Archive>,
    resources: Vec<SourceResource>,
    embedded: HashMap<blake3::Hash, String>,
    total: u64,
    diagrams: usize,
}

impl Media<'_> {
    fn insert(&mut self, mime: &str, bytes: Vec<u8>) -> Option<String> {
        let hash = blake3::hash(&bytes);
        if let Some(path) = self.embedded.get(&hash) {
            return Some(path.clone());
        }
        let size = bytes.len() as u64;
        if size == 0 || size > assets::MAX_IMAGE || self.total + size > assets::MAX_TOTAL {
            return None;
        }
        self.total += size;
        let ext = mime.strip_prefix("image/")?.trim_end_matches("+xml");
        let path = format!("Text/embedded-{}.{ext}", self.resources.len());
        self.resources.push(SourceResource {
            path: path.clone(),
            media_type: mime.into(),
            bytes,
        });
        self.embedded.insert(hash, path.clone());
        Some(path)
    }

    fn resolve(&mut self, url: &str) -> Option<String> {
        if !url.starts_with("data:") {
            return self.archive?.resolve(url);
        }
        let data = data_url::DataUrl::process(url).ok()?;
        let mime = data.mime_type();
        if mime.type_ != "image"
            || !matches!(
                mime.subtype.as_str(),
                "png" | "jpeg" | "gif" | "webp" | "bmp" | "svg+xml"
            )
        {
            return None;
        }
        let (bytes, _) = data.decode_to_vec().ok()?;
        self.insert(&format!("image/{}", mime.subtype), bytes)
    }

    fn image(&mut self, url: &str, alt: &str) -> String {
        if let Some(path) = self.resolve(url) {
            return img(&path, alt);
        }
        let label = if alt.is_empty() { "图片" } else { alt };
        let label = format!("［{}］", escape_text(label));
        if url.starts_with("https://") || url.starts_with("http://") {
            format!("{}{label}</a>", link(url))
        } else {
            label
        }
    }

    fn diagram(&mut self, source: &str) -> Option<String> {
        if source.len() > 16 * 1024 || source.lines().count() > 128 || self.diagrams >= 32 {
            return None;
        }
        self.diagrams += 1;
        let svg = std::panic::catch_unwind(|| {
            mermaid_rs_renderer::render_strict(source, Default::default())
        })
        .ok()?
        .ok()?;
        self.insert("image/svg+xml", svg.into_bytes())
            .map(|path| img(&path, "Mermaid"))
    }
}

fn img(path: &str, alt: &str) -> String {
    format!(
        r#"<img src="{}" alt="{}" />"#,
        path.trim_start_matches("Text/"),
        escape_attribute(alt)
    )
}

fn text(events: &[Event<'_>]) -> String {
    let mut s = String::new();
    for e in events {
        match e {
            Event::Text(v) | Event::Code(v) | Event::InlineMath(v) | Event::DisplayMath(v) => {
                s.push_str(v)
            }
            Event::SoftBreak | Event::HardBreak => s.push(' '),
            _ => {}
        }
    }
    s
}

#[derive(Default)]
struct Document<'a> {
    media: Media<'a>,
    notes: HashMap<String, usize>,
    ids: HashSet<String>,
    counters: HashMap<String, usize>,
    headings: Vec<(u8, SourceTocEntry)>,
    chapter: String,
    chapter_title: String,
    continuation: bool,
    has_body: bool,
}

impl Document<'_> {
    fn slug(&mut self, label: &str) -> String {
        let mut base: String = label
            .to_lowercase()
            .chars()
            .filter_map(|c| {
                if c.is_whitespace() {
                    Some('-')
                } else if c.is_alphanumeric() || matches!(c, '-' | '_') {
                    Some(c)
                } else {
                    None
                }
            })
            .collect();
        if base.is_empty() {
            base = "section".into();
        }
        let n = self.counters.entry(base.clone()).or_default();
        loop {
            let id = if *n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            *n += 1;
            if self.ids.insert(id.clone()) {
                return id;
            }
        }
    }

    fn flush(&mut self, book: &mut SourceBook) {
        if self.chapter.trim().is_empty() {
            return;
        }
        book.sections.push(SourceSection {
            title: self.chapter_title.clone(),
            content: SectionContent::Html(mem::take(&mut self.chapter)),
            linear: true,
            properties: if self.continuation {
                vec![CONTINUATION_SECTION_PROPERTY.into()]
            } else {
                vec![]
            },
        });
        self.has_body = false;
    }

    fn note(&mut self, name: &str) -> usize {
        let next = self.notes.len() + 1;
        *self.notes.entry(name.into()).or_insert(next)
    }

    fn block(&mut self, book: &mut SourceBook, mut events: Vec<Event<'_>>) {
        let heading = match events.first() {
            Some(Event::Start(Tag::Heading { level, .. })) => Some((*level as u8, text(&events))),
            _ => None,
        };
        let chapter_break = heading.as_ref().is_some_and(|(level, _)| *level <= 2);
        if (chapter_break && self.has_body) || self.chapter.len() >= 96 * 1024 {
            self.flush(book);
            self.continuation = !chapter_break;
        }
        if let Some((level, label)) = heading {
            let label = label.trim();
            if !label.is_empty() {
                let slug = self.slug(label);
                if let Event::Start(Tag::Heading { id, .. }) = &mut events[0] {
                    *id = Some(slug.clone().into());
                }
                if level == 1 && book.metadata.title.is_empty() {
                    book.metadata.title = label.into();
                }
                if chapter_break || self.chapter.is_empty() {
                    self.chapter_title = label.into();
                }
                self.headings.push((
                    level,
                    SourceTocEntry {
                        label: label.into(),
                        href: format!("Text/section-{}.xhtml#{slug}", book.sections.len() + 1),
                        children: vec![],
                    },
                ));
            }
        } else {
            self.has_body = true;
        }
        if let Some(Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang)))) = events.first()
            && lang
                .split_whitespace()
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case("mermaid"))
            && let Some(image) = self.media.diagram(&text(&events))
        {
            self.chapter.push_str(&format!("<p>{image}</p>\n"));
            return;
        }
        let mut events = events.into_iter();
        let mut output = Vec::with_capacity(events.len());
        while let Some(event) = events.next() {
            let html = match event {
                Event::Start(Tag::Image { dest_url, .. }) => {
                    let mut depth = 1;
                    let mut contents = Vec::new();
                    for alt in events.by_ref() {
                        match alt {
                            Event::Start(Tag::Image { .. }) => depth += 1,
                            Event::End(TagEnd::Image) => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => contents.push(alt),
                        }
                    }
                    self.media.image(&dest_url, &text(&contents))
                }
                Event::Html(h) | Event::InlineHtml(h) => {
                    sanitize(&h, |url, alt| self.media.image(url, alt))
                }
                Event::Start(Tag::Link { dest_url, .. }) => link(&dest_url),
                Event::End(TagEnd::Link) => "</a>".into(),
                Event::Start(Tag::BlockQuote(Some(kind))) => {
                    let label = match kind {
                        BlockQuoteKind::Note => "备注",
                        BlockQuoteKind::Tip => "提示",
                        BlockQuoteKind::Important => "重要",
                        BlockQuoteKind::Warning => "警告",
                        BlockQuoteKind::Caution => "注意",
                    };
                    format!("<blockquote><p><strong>{label}</strong></p>")
                }
                Event::TaskListMarker(done) => if done { "☑ " } else { "☐ " }.into(),
                Event::FootnoteReference(name) => {
                    let n = self.note(&name);
                    format!(r##"<a role="doc-noteref" href="#md.fn.{n}"><sup>{n}</sup></a>"##)
                }
                Event::Start(Tag::FootnoteDefinition(name)) => {
                    let n = self.note(&name);
                    format!(r#"<aside role="doc-footnote" id="md.fn.{n}">"#)
                }
                Event::End(TagEnd::FootnoteDefinition) => "</aside>".into(),
                Event::InlineMath(tex) => format!(
                    r#"<span class="math math-inline">{}</span>"#,
                    escape_text(&tex)
                ),
                Event::DisplayMath(tex) => format!(
                    r#"<span class="math math-display">{}</span>"#,
                    escape_text(&tex)
                ),
                e => {
                    output.push(e);
                    continue;
                }
            };
            output.push(Event::Html(CowStr::from(html)));
        }
        push_html(&mut self.chapter, output.into_iter());
    }
}

pub(super) fn build(
    book: &mut SourceBook,
    body: &str,
    archive: Option<&Archive>,
    cover: Option<&str>,
    fallback: &str,
) -> Result<(), FormatError> {
    let mut doc = Document {
        chapter_title: fallback.into(),
        media: Media {
            archive,
            ..Default::default()
        },
        ..Default::default()
    };
    book.cover_path = cover.and_then(|url| doc.media.resolve(url));
    let mut block = Vec::new();
    let mut depth = 0;
    for (mut event, range) in parser(body).into_offset_iter() {
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::InlineMath(tex)
                if tex.starts_with(char::is_numeric)
                    && (tex.ends_with(char::is_whitespace)
                        || body[range.end..].starts_with(char::is_numeric)) =>
            {
                event = Event::Text(body[range].into());
            }
            _ => {}
        }
        if depth > 128 {
            return Err(error("Markdown 嵌套层数过多"));
        }
        block.push(event);
        if depth == 0 {
            doc.block(book, mem::take(&mut block));
        }
    }
    doc.flush(book);
    if book.sections.is_empty() {
        return Err(error("没有可阅读的 Markdown 内容"));
    }
    if book.metadata.title.is_empty() {
        book.metadata.title = fallback.to_owned();
    }
    book.resources = doc.media.resources;
    let mut stack: Vec<(u8, SourceTocEntry)> = Vec::new();
    for (level, entry) in doc.headings.into_iter().rev() {
        let mut entry = entry;
        while stack.last().is_some_and(|(prev, _)| *prev > level) {
            entry.children.push(stack.pop().unwrap().1);
        }
        stack.push((level, entry));
    }
    book.table_of_contents = stack.into_iter().rev().map(|(_, h)| h).collect();
    Ok(())
}
