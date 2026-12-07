//! Shared TOC ↔ body heading translation matching and canonicalization.
use rebook_publication::{Block, Inline, InlineRole, LinkRole, PublicationUrl, Section, SourceRange, TextBlockKind};
use std::sync::LazyLock;

fn block_source_range(block: &Block) -> Option<&SourceRange> {
    match block {
        Block::Text(text) => text.source.as_ref(),
        Block::Quote(quote) => quote.source.as_ref(),
        Block::Table(table) => table.source.as_ref(),
        Block::Image(image) => image.source.as_ref(),
        Block::Figure(figure) => figure.source.as_ref(),
        Block::Note(note) => note.source.as_ref(),
        Block::Separator(_) | Block::LineBreak | Block::PageBreak => None,
    }
}

pub fn ordinal_title(text: &str) -> Option<(&str, &str)> {
    static PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:(?:chapter|part|book|volume|section)\s+(?:[0-9]+|[ivxlcdm]+)|第[零〇一二三四五六七八九十百千两0-9０-９]+[章节篇部卷回]|[0-9]+(?:\.[0-9]+)*[.)、．）]?)\s*[:：.\-–—]?\s*").unwrap()
    });
    let text = text.trim();
    let prefix = PREFIX.find(text)?;
    Some((&text[..prefix.end()], &text[prefix.end()..]))
}

pub fn preserve_ordinal(original: &str, translated: &str) -> String {
    if let Some((ordinal, _)) = ordinal_title(original)
        && ordinal_title(&plain(translated)).is_none()
    {
        return format!("{} {}", ordinal.trim(), translated.trim());
    }
    translated.to_owned()
}

pub fn heading_text(block: &Block) -> Option<String> {
    let Block::Text(text) = block else {
        return None;
    };
    text.kind.is_heading().then(|| {
        text.content
            .iter()
            .flat_map(Inline::text_runs)
            .map(|run| run.text.as_str())
            .collect()
    })
}

fn split_title(section: &Section, row: &rebook_reader::TocViewItem) -> Option<usize> {
    let (ordinal, title) = ordinal_title(&row.label)?;
    if title.is_empty() {
        return None;
    }
    let normalize = |text: &str| {
        text.chars()
            .filter(|ch| ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    for (index, block) in section.blocks.iter().take(8).enumerate() {
        let Some(text) = heading_text(block) else {
            continue;
        };
        if !ordinal_title(&text).is_some_and(|(_, title)| title.is_empty()) {
            continue;
        }
        if rebook_publication::heading_ordinal_key(ordinal)
            != rebook_publication::heading_ordinal_key(&text)
        {
            continue;
        }
        if row
            .target
            .as_ref()
            .and_then(PublicationUrl::fragment)
            .is_some_and(|fragment| {
                !section.anchors.iter().any(|anchor| {
                    anchor.fragment == fragment
                        && block_source_range(block)
                            .is_some_and(|source| source.start.node == anchor.source.node)
                })
            })
        {
            continue;
        }
        let next = section
            .blocks
            .iter()
            .enumerate()
            .skip(index + 1)
            .find(|(_, block)| {
                !matches!(block, Block::Image(_) | Block::LineBreak | Block::PageBreak)
                    && !rebook_publication::is_heading_separator(block)
            })?;
        if heading_text(next.1).is_some_and(|text| normalize(&text) == normalize(title)) {
            return Some(next.0);
        }
    }
    None
}

pub fn plain(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        output.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some(end) = tail.find('>') {
            let tag = tail[1..end]
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            if tag.starts_with("t-")
                || ["strong", "em", "b", "i", "u", "sup", "sub", "small", "big"].contains(&tag)
            {
                rest = &tail[end + 1..];
                continue;
            }
        }
        output.push('<');
        rest = &tail[1..];
    }
    output.push_str(rest);
    output
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}

pub fn linked_rows(
    section: &Section,
    index: usize,
    rows: &[rebook_reader::TocViewItem],
) -> Vec<String> {
    let Some(Block::Text(heading)) = section.blocks.get(index) else {
        return Vec::new();
    };
    if heading.content.iter().any(|i| {
        !matches!(
            i,
            Inline::Text(r)
                if r.style.inline_role == InlineRole::Normal
                    && r.style.link_role != LinkRole::FootnoteReference
        )
    }) {
        return Vec::new();
    }
    let Some(source) = &heading.source else {
        return Vec::new();
    };
    let candidates = rows
        .iter()
        .filter(|row| {
            row.target.as_ref().is_some_and(|target| {
                target.path() == section.href.path()
                    && (split_title(section, row).is_some()
                        || target.fragment().is_none_or(|fragment| {
                            section.anchors.iter().any(|a| {
                                a.fragment == fragment
                                    && a.source.spine == source.start.spine
                                    && a.source.node == source.start.node
                            })
                        }))
            })
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Vec::new();
    }
    if !matches!(heading.kind, TextBlockKind::Heading(_))
        && heading
            .content
            .iter()
            .filter_map(|i| {
                if let Inline::Text(t) = i {
                    Some(t.text.len())
                } else {
                    None
                }
            })
            .sum::<usize>()
            > 1024
    {
        return Vec::new();
    }
    let first_heading = matches!(heading.kind, TextBlockKind::Heading(_))
        .then(|| {
            section.blocks.iter().position(
                |b| matches!(b, Block::Text(t) if matches!(t.kind, TextBlockKind::Heading(_))),
            )
        })
        .flatten();
    let original = heading
        .content
        .iter()
        .filter_map(|i| {
            if let Inline::Text(r) = i {
                Some(r.text.as_str())
            } else {
                None
            }
        })
        .collect::<String>();
    let normalize = |s: &str| {
        s.trim_start_matches(|c: char| c.is_ascii_digit() || ".):- ".contains(c))
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let normalized = normalize(&original);
    candidates
        .into_iter()
        .filter(|row| {
            if let Some(title) = split_title(section, row) {
                return title == index;
            }
            let text_match = !normalized.is_empty() && normalize(&row.label) == normalized;
            if !matches!(heading.kind, TextBlockKind::Heading(_)) && !text_match {
                return false;
            }
            row.target.as_ref().is_some_and(|target| {
                target.path() == section.href.path()
                    && match target.fragment() {
                        Some(fragment) => section.anchors.iter().any(|a| {
                            a.fragment == fragment
                                && a.source.spine == source.start.spine
                                && a.source.node == source.start.node
                        }),
                        None => first_heading == Some(index) || text_match,
                    }
            })
        })
        .map(|row| row.id.clone())
        .collect()
}
