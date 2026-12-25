//! Recover unmarked subheadings after the source's other block heuristics.
use super::{Block, Inline, Section, TextBlock, TextBlockKind, body};
use rebook_publication::{InlineRole, LinkRole};

fn uppercase_label(block: &TextBlock) -> Option<String> {
    let mut value = String::new();
    for inline in &block.content {
        match inline {
            Inline::Break => {
                if !value.ends_with(' ') && !value.is_empty() {
                    value.push(' ');
                }
            }
            Inline::Text(run) => {
                if run.style.inline_role == InlineRole::PageMarker {
                    continue;
                }
                if run.link.is_some()
                    || run.style.inline_role != InlineRole::Normal
                    || run.style.link_role != LinkRole::Normal
                    || run.style.inline_citation != 0
                    || run.style.citation
                    || value.len() + run.text.len() > 384
                {
                    return None;
                }
                value.push_str(&run.text);
            }
            _ => return None,
        }
    }
    let value = value.trim();
    let mut letters = 0;
    for ch in value.chars().filter(|ch| ch.is_alphabetic()) {
        if !ch.is_uppercase() {
            return None;
        }
        letters += 1;
    }
    // Exclude 1-2 letter state/country codes (e.g. LA, FL, MS) and alphanumeric catalog IDs.
    let has_catalog_id = value.split_whitespace().any(|word| {
        let has_alpha = word.chars().any(char::is_alphabetic);
        let has_digit = word.chars().any(|ch| ch.is_ascii_digit());
        has_alpha && has_digit && word.len() >= 4
    });
    if letters < 3
        || has_catalog_id
        || value.ends_with(['.', '。', '．', '!', '！', '…', ';', '；'])
        || value.contains([
            '=', '∑', '∫', '≤', '≥', '→', '@', '\\', '{', '}', '<', '>',
        ])
    {
        return None;
    }
    Some(value.to_owned())
}

fn other_block_candidate(block: &TextBlock, value: &str) -> bool {
    let style = block.style.clone();
    if style.list_group.is_some()
        || style.authored_list_marker.is_some()
        || style.list_marker_format.is_some()
        || style.semantic_alignment.is_some()
        || style.literal_links
        || style.indent < -0.5
        || style.margin_start >= 20.0
        || style.margin_start_fraction >= 0.08
    {
        return true;
    }
    if value.starts_with([
        '“', '‘', '"', '「', '『', '©', '—', '–', '-', '•', '●', '▪', '*', '†', '[', '(', '【',
    ]) || rebook_publication::media_references::caption_label(value).is_some()
        || rebook_publication::media_notes::is_annotation(value)
    {
        return true;
    }
    let first = value.split_whitespace().next().unwrap_or_default();
    let ordinal = first.trim_end_matches(['.', ')', ':', '．', '）', '、', '：']);
    (!ordinal.is_empty()
        && (ordinal.chars().all(|ch| ch.is_ascii_digit())
            || ordinal != first
                && (ordinal.chars().count() == 1
                    || ordinal
                        .chars()
                        .all(|ch| matches!(ch, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M')))))
        || [
            "FIGURE ",
            "FIG.",
            "TABLE ",
            "PLATE ",
            "ILLUSTRATION ",
            "EXHIBIT ",
            "SOURCE ",
            "CREDIT ",
            "COPYRIGHT",
            "ISBN",
            "WWW.",
            "BY ",
            "LIST OF ",
        ]
        .iter()
        .any(|prefix| value.starts_with(prefix))
        || matches!(value, "TABLE OF CONTENTS" | "ALL RIGHTS RESERVED")
}

pub(super) fn recover(section: &mut Section, _bold_baseline: bool) {
    let mut level = 3;
    for i in 0..section.blocks.len() {
        let Block::Text(t) = &section.blocks[i] else {
            continue;
        };
        if let TextBlockKind::Heading(parent) = t.kind {
            level = parent.saturating_add(1).min(6);
            continue;
        }
        if !body(t) {
            continue;
        }
        let Some(value) = uppercase_label(t) else {
            continue;
        };
        if other_block_candidate(t, &value) {
            continue;
        }
        // Keep unlabelled uppercase captions immediately following an image/figure as captions.
        if i > 0
            && matches!(
                section.blocks[i - 1],
                Block::Image(_) | Block::Figure(_)
            )
        {
            continue;
        }
        if let Block::Text(t) = &mut section.blocks[i] {
            t.set_unified_heading(TextBlockKind::Heading(level));
        }
    }
}
