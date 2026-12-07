//! Source-based selection edits, shared by desktop and mobile. Notes remain
//! independent records; merging or removing plain highlights never discards them.
use super::*;
use rebook_publication::{BookSource, SourceRange};

#[derive(Clone, Copy)]
pub enum SelectionAction {
    Add,
    Toggle,
    Remove(HighlightMatch),
}

#[derive(Clone, Copy)]
pub enum HighlightMatch {
    Contains,
    Overlaps,
}

impl HighlightMatch {
    fn matches(self, row: &StoredHighlight, ranges: &[SourceRange]) -> bool {
        if row.note.is_some() || ranges.is_empty() {
            return false;
        }
        match self {
            Self::Contains => {
                let stored = normalize(&row.ranges);
                ranges.iter().all(|range| {
                    stored.iter().any(|part| {
                        part == range
                            || same_text_node(part, range)
                                && part.start.text_offset <= range.start.text_offset
                                && range.start.text_offset < range.end.text_offset
                                && range.end.text_offset <= part.end.text_offset
                    })
                })
            }
            Self::Overlaps => intersects(&row.ranges, ranges),
        }
    }
}

pub fn normalize(ranges: &[SourceRange]) -> Vec<SourceRange> {
    let mut result = ranges.to_vec();
    result.sort_by(|a, b| {
        (
            a.start.spine.as_str(),
            &a.start.node,
            a.start.text_offset,
            &a.end.node,
            a.end.text_offset,
        )
            .cmp(&(
                b.start.spine.as_str(),
                &b.start.node,
                b.start.text_offset,
                &b.end.node,
                b.end.text_offset,
            ))
    });
    let mut merged: Vec<SourceRange> = Vec::new();
    for range in result {
        if let Some(last) = merged.last_mut()
            && last.start.spine == range.start.spine
            && last.start.node == range.start.node
            && last.end.spine == last.start.spine
            && last.end.node == last.start.node
            && range.end.spine == range.start.spine
            && range.end.node == range.start.node
            && range.start.text_offset <= last.end.text_offset
        {
            last.end.text_offset = last.end.text_offset.max(range.end.text_offset);
        } else if merged.last() != Some(&range) {
            merged.push(range);
        }
    }
    merged
}
pub fn same_ranges(left: &[SourceRange], right: &[SourceRange]) -> bool {
    normalize(left) == normalize(right)
}

fn same_text_node(left: &SourceRange, right: &SourceRange) -> bool {
    left.start.spine == right.start.spine
        && left.start.node == right.start.node
        && left.end.spine == left.start.spine
        && left.end.node == left.start.node
        && right.end.spine == right.start.spine
        && right.end.node == right.start.node
}

pub fn intersects(left: &[SourceRange], right: &[SourceRange]) -> bool {
    left.iter().any(|a| {
        right.iter().any(|b| {
            a == b
                || same_text_node(a, b)
                    && a.start.text_offset < b.end.text_offset
                    && b.start.text_offset < a.end.text_offset
        })
    })
}
pub fn has_highlight(
    rows: &[StoredHighlight],
    ranges: &[SourceRange],
    matching: HighlightMatch,
) -> bool {
    rows.iter().any(|row| matching.matches(row, ranges))
}

/// Returns all thought records (`note.is_some()`) in the connected component of
/// overlapping ranges containing `seed_id`, sorted by `created_at` ascending.
/// This is purely for hit-testing / popup display; records are never merged.
pub fn overlapping_thought_cluster(
    rows: &[StoredHighlight],
    seed_id: &str,
) -> Vec<StoredHighlight> {
    thought_clusters(rows, |thought| thought.id == seed_id)
}

/// Returns the connected components of thoughts that intersect the target,
/// ordered by creation time and ID. The source ranges are left untouched.
pub fn overlapping_thoughts_for_ranges(
    rows: &[StoredHighlight],
    target_ranges: &[SourceRange],
) -> Vec<StoredHighlight> {
    thought_clusters(rows, |thought| intersects(&thought.ranges, target_ranges))
}

fn thought_clusters(
    rows: &[StoredHighlight],
    is_seed: impl Fn(&StoredHighlight) -> bool,
) -> Vec<StoredHighlight> {
    let thoughts: Vec<_> = rows.iter().filter(|row| row.note.is_some()).collect();
    let mut visited: Vec<_> = thoughts.iter().map(|thought| is_seed(thought)).collect();
    let mut stack: Vec<_> = visited
        .iter()
        .enumerate()
        .filter_map(|(index, &seed)| seed.then_some(index))
        .collect();
    while let Some(index) = stack.pop() {
        for (other_index, other) in thoughts.iter().enumerate() {
            if !visited[other_index] && intersects(&thoughts[index].ranges, &other.ranges) {
                visited[other_index] = true;
                stack.push(other_index);
            }
        }
    }
    let mut cluster: Vec<_> = thoughts
        .into_iter()
        .zip(visited)
        .filter(|(_, visited)| *visited)
        .map(|(thought, _)| thought.clone())
        .collect();
    cluster.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    cluster
}

/// Rebuild the complete union quote in document order, parsing only touched
/// spine items. Do not concatenate overlapping quotes or compare node IDs as order.
fn resolve_quote(
    source: &dyn BookSource,
    ranges: &[SourceRange],
) -> HighlightResult<(Vec<SourceRange>, String)> {
    let (resolved, quote) = resolve_text_quote(source, ranges)?;
    if !same_ranges(&resolved, ranges) {
        return Err(std::io::Error::other("Cannot resolve the complete highlight range").into());
    }
    Ok((resolved, quote))
}

/// Extract the authored text in document order, excluding non-text focus ranges.
pub fn resolve_text_quote(
    source: &dyn BookSource,
    ranges: &[SourceRange],
) -> HighlightResult<(Vec<SourceRange>, String)> {
    let mut resolved = Vec::new();
    let mut quotes = Vec::new();
    for (index, spine) in source.book().sections.iter().enumerate() {
        if !ranges.iter().any(|r| r.start.spine == spine.id) {
            continue;
        }
        let section = source.parse_section(index)?;
        for text in section.blocks.iter().flat_map(|b| b.text_blocks()) {
            let Some(owner) = &text.source else {
                continue;
            };
            if owner.start.node != owner.end.node {
                continue;
            }
            let mut parts = ranges
                .iter()
                .filter(|r| {
                    r.start.spine == owner.start.spine
                        && r.start.node == owner.start.node
                        && r.end.node == owner.end.node
                })
                .collect::<Vec<_>>();
            parts.sort_by_key(|r| r.start.text_offset);
            if parts.is_empty() {
                continue;
            }
            // Keep the same source-coordinate lengths as ReaderSession: ruby
            // annotations and generated math/image labels consume no prose chars.
            let prose = text
                .content
                .iter()
                .map(|inline| match inline {
                    rebook_publication::Inline::Text(run) => run.text.clone(),
                    rebook_publication::Inline::Ruby(run) => run.base_text(),
                    rebook_publication::Inline::Math(run) => {
                        run.original_text().unwrap_or_default()
                    }
                    rebook_publication::Inline::Image(_) => String::new(),
                    rebook_publication::Inline::Break => "\n".into(),
                })
                .collect::<String>();
            let chars = prose.chars().collect::<Vec<_>>();
            if chars.len() as u64
                != owner
                    .end
                    .text_offset
                    .saturating_sub(owner.start.text_offset)
            {
                continue;
            }
            let mut block_quote = String::new();
            for part in parts {
                let start = part.start.text_offset.max(owner.start.text_offset);
                let end = part.end.text_offset.min(owner.end.text_offset);
                if end <= start {
                    continue;
                }
                let mut range = part.clone();
                range.start.text_offset = start;
                range.end.text_offset = end;
                block_quote.extend(
                    &chars[(start - owner.start.text_offset) as usize
                        ..(end - owner.start.text_offset) as usize],
                );
                resolved.push(range);
            }
            if !block_quote.is_empty() {
                quotes.push(block_quote);
            }
        }
    }
    Ok((resolved, quotes.join("\n\n")))
}

impl HighlightStore {
    /// Runs on a persistence worker. Optimistic comparison prevents a source
    /// lookup from holding SQLite's write lock or overwriting a concurrent edit.
    pub fn save_selection(
        &self,
        source: &dyn BookSource,
        requested: StoredHighlight,
        action: SelectionAction,
    ) -> HighlightResult<Vec<StoredHighlight>> {
        for _ in 0..4 {
            let rows = self.repository.highlights_for_book(&requested.book_id)?;
            let mut remove = Vec::new();
            let mut replacement = requested.clone();
            if requested.note.is_some() {
                // An existing ID edits that thought. A new ID adds a separate thought.
                if let Some(existing) = rows
                    .iter()
                    .find(|a| a.id == requested.id && a.note.is_some())
                {
                    replacement.id.clone_from(&existing.id);
                    replacement.created_at = existing.created_at;
                    replacement.ranges.clone_from(&existing.ranges);
                    replacement.quote.clone_from(&existing.quote);
                }
            } else {
                let matching = match action {
                    SelectionAction::Add => None,
                    SelectionAction::Toggle => Some(HighlightMatch::Contains),
                    SelectionAction::Remove(matching) => Some(matching),
                };
                if let Some(matching) = matching {
                    remove.extend(
                        rows.iter()
                            .filter(|row| matching.matches(row, &replacement.ranges))
                            .map(|row| row.id.clone()),
                    );
                    if matches!(action, SelectionAction::Remove(_)) || !remove.is_empty() {
                        if self
                            .repository
                            .apply_selection_edit(&requested.book_id, &rows, &remove, None)?
                        {
                            return self.repository.highlights_for_book(&requested.book_id);
                        }
                        continue;
                    }
                }
                // A new range may bridge two old ones. Close the whole overlap
                // component; merely adjacent, nonoverlapping highlights stay separate.
                loop {
                    let mut changed = false;
                    for row in &rows {
                        if row.note.is_some()
                            || remove.contains(&row.id)
                            || !intersects(&replacement.ranges, &row.ranges)
                        {
                            continue;
                        }
                        remove.push(row.id.clone());
                        replacement.ranges.extend(row.ranges.clone());
                        replacement.ranges = normalize(&replacement.ranges);
                        changed = true;
                    }
                    if !changed {
                        break;
                    }
                }
                if let Some(oldest) = rows
                    .iter()
                    .filter(|r| remove.contains(&r.id))
                    .min_by_key(|r| (r.created_at, &r.id))
                {
                    replacement.id.clone_from(&oldest.id);
                    replacement.created_at = oldest.created_at;
                    if same_ranges(&oldest.ranges, &replacement.ranges) {
                        replacement.ranges.clone_from(&oldest.ranges);
                        replacement.quote.clone_from(&oldest.quote);
                    } else {
                        (replacement.ranges, replacement.quote) =
                            resolve_quote(source, &replacement.ranges)?;
                    }
                }
            }
            if self.repository.apply_selection_edit(
                &requested.book_id,
                &rows,
                &remove,
                Some(&replacement),
            )? {
                return self.repository.highlights_for_book(&requested.book_id);
            }
        }
        Err(std::io::Error::other("Highlights changed concurrently; please retry").into())
    }
}

#[cfg(test)]
mod tests;
