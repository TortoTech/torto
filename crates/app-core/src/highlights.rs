use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rebook_publication::SourceRange;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod selection;

pub type HighlightResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredHighlight {
    pub id: String,
    pub book_id: String,
    pub ranges: Vec<SourceRange>,
    pub quote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: u64,
}

impl StoredHighlight {
    pub fn with_note(
        book_id: String,
        ranges: Vec<SourceRange>,
        quote: String,
        note: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            book_id,
            ranges,
            quote,
            note: note.and_then(|note| {
                let note = note.trim().to_owned();
                (!note.is_empty()).then_some(note)
            }),
            created_at: unix_timestamp_millis(),
        }
    }
}

/// Rebind legacy TXT highlights only when the exact selected text is still
/// present at the old paragraph offset. Never guess after a decoding change.
/// This runs in the book-open worker and holds at most one section at a time.
pub fn rebind_txt_highlights(
    source: &dyn rebook_publication::BookSource,
    highlights: &mut [StoredHighlight],
    repository: &dyn HighlightRepository,
) {
    use rebook_publication::Inline;
    let book = source.book();
    let mut by_section = std::collections::BTreeMap::<usize, Vec<usize>>::new();
    for (index, h) in highlights.iter().enumerate() {
        let [r] = h.ranges.as_slice() else { continue };
        if r.start.node != r.end.node || r.start.text_offset >= r.end.text_offset {
            continue;
        }
        if let Some(i) = book.txt_section_for(&r.start)
            && book.sections[i].id != r.start.spine
        {
            by_section.entry(i).or_default().push(index);
        }
    }
    let mut repairs=Vec::new();
    let mut indices=Vec::new();
    for (i,keys) in by_section {
        let Ok(section)=source.parse_section(i) else {continue};
        for index in keys{
            let h=&highlights[index];
            let mut r=h.ranges[0].clone();
            let Some(block)=section.blocks.iter().flat_map(|b|b.text_blocks()).find(|b|
                b.source.as_ref().is_some_and(|range|range.start.node==r.start.node)) else {continue};
            let text=block.content.iter().filter_map(|item|match item {
                Inline::Text(t)=>Some(t.text.clone()), Inline::Ruby(r)=>Some(r.base_text()),_=>None
            }).collect::<String>();
            let selected=text.chars().skip(r.start.text_offset as usize)
                .take((r.end.text_offset-r.start.text_offset) as usize).collect::<String>();
            if selected.is_empty() || selected!=h.quote {continue;}
            book.rebind_txt_anchor(&mut r.start);
            book.rebind_txt_anchor(&mut r.end);
            repairs.push((h.clone(), vec![r]));
            indices.push(index);
        }
    }
    if !repairs.is_empty()
        && let Ok(saved) = repository.repair_ranges_batch(&repairs)
    {
        for ((idx, (_, ranges)), updated) in indices.into_iter().zip(repairs).zip(saved) {
            if updated {
                highlights[idx].ranges = ranges;
            }
        }
    }
}

pub trait HighlightRepository: Send + Sync {
    fn compact_conflicts(&self, _book_id: &str) -> HighlightResult<usize> {
        Ok(0)
    }
    fn highlights_for_book(&self, book_id: &str) -> HighlightResult<Vec<StoredHighlight>>;
    fn insert_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<()>;
    fn update_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<bool>;
    fn remove_highlight(&self, id: &str) -> HighlightResult<bool>;
    /// Compare the live book snapshot and apply one selection edit. Persistent
    /// repositories override this to commit replacement and tombstones atomically.
    fn apply_selection_edit(&self, book: &str, expected: &[StoredHighlight], removed: &[String], replacement: Option<&StoredHighlight>) -> HighlightResult<bool> {
        let mut current = self.highlights_for_book(book)?; current.sort_by(|a,b|a.id.cmp(&b.id));
        let mut expected = expected.to_vec(); expected.sort_by(|a,b|a.id.cmp(&b.id));
        if current != expected { return Ok(false); }
        for id in removed { self.remove_highlight(id)?; }
        if let Some(value) = replacement {
            if current.iter().any(|row| row.id == value.id) && !removed.contains(&value.id) { self.update_highlight(value)?; }
            else { self.insert_highlight(value)?; }
        }
        Ok(true)
    }

    fn range_checks(
        &self,
        _book_id: &str,
    ) -> HighlightResult<std::collections::HashMap<String, String>> {
        Ok(std::collections::HashMap::new())
    }
    fn save_range_checks(&self, _checks: &[(StoredHighlight, String)]) -> HighlightResult<()> {
        Ok(())
    }
    fn repair_ranges_batch(
        &self,
        repairs: &[(StoredHighlight, Vec<SourceRange>)],
    ) -> HighlightResult<Vec<bool>> {
        repairs
            .iter()
            .map(|(expected, ranges)| self.repair_ranges(expected, ranges))
            .collect()
    }
    fn repair_ranges(
        &self,
        _expected: &StoredHighlight,
        _ranges: &[SourceRange],
    ) -> HighlightResult<bool> {
        Ok(false)
    }
}

#[derive(Clone)]
pub struct HighlightStore {
    repository: Arc<dyn HighlightRepository>,
}

impl HighlightStore {
    pub fn compact_conflicts(&self, book_id: &str) -> HighlightResult<usize> {
        self.repository.compact_conflicts(book_id)
    }

    pub fn from_repository(repository: impl HighlightRepository + 'static) -> Self {
        Self {
            repository: Arc::new(repository),
        }
    }

    pub fn for_book(&self, book_id: &str) -> Vec<StoredHighlight> {
        self.repository
            .highlights_for_book(book_id)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to load highlights from sync store");
                Vec::new()
            })
    }

    pub fn insert(&mut self, highlight: &StoredHighlight) -> HighlightResult<()> {
        self.repository.insert_highlight(highlight)
    }

    pub fn update(&mut self, highlight: &StoredHighlight) -> HighlightResult<bool> {
        self.repository.update_highlight(highlight)
    }

    pub fn range_checks(
        &self,
        book_id: &str,
    ) -> HighlightResult<std::collections::HashMap<String, String>> {
        self.repository.range_checks(book_id)
    }

    pub fn save_range_checks(&self, checks: &[(StoredHighlight, String)]) -> HighlightResult<()> {
        self.repository.save_range_checks(checks)
    }

    pub fn repair_ranges_batch(
        &self,
        repairs: &[(StoredHighlight, Vec<SourceRange>)],
    ) -> HighlightResult<Vec<bool>> {
        self.repository.repair_ranges_batch(repairs)
    }

    pub fn remove(&mut self, id: &str) -> HighlightResult<bool> {
        self.repository.remove_highlight(id)
    }
}

fn unix_timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use rebook_publication::{SourceAnchor, SourceRange, SpineItemId};

    use super::{HighlightRepository, HighlightResult, HighlightStore, StoredHighlight};

    #[derive(Clone, Default)]
    struct MemoryRepository {
        highlights: Arc<Mutex<Vec<StoredHighlight>>>,
    }

    impl HighlightRepository for MemoryRepository {
        fn highlights_for_book(&self, book_id: &str) -> HighlightResult<Vec<StoredHighlight>> {
            Ok(self
                .highlights
                .lock()
                .unwrap()
                .iter()
                .filter(|highlight| highlight.book_id == book_id)
                .cloned()
                .collect())
        }

        fn insert_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<()> {
            self.highlights.lock().unwrap().push(highlight.clone());
            Ok(())
        }

        fn update_highlight(&self, highlight: &StoredHighlight) -> HighlightResult<bool> {
            let mut highlights = self.highlights.lock().unwrap();
            let Some(existing) = highlights.iter_mut().find(|item| item.id == highlight.id) else {
                return Ok(false);
            };
            *existing = highlight.clone();
            Ok(true)
        }

        fn remove_highlight(&self, id: &str) -> HighlightResult<bool> {
            let mut highlights = self.highlights.lock().unwrap();
            let previous_len = highlights.len();
            highlights.retain(|highlight| highlight.id != id);
            Ok(highlights.len() != previous_len)
        }
    }

    fn new_store(repository: &MemoryRepository) -> HighlightStore {
        HighlightStore {
            repository: Arc::new(repository.clone()),
        }
    }

    #[test]
    fn highlights_round_trip_and_are_scoped_by_book() {
        let repository = MemoryRepository::default();
        let mut store = new_store(&repository);
        let range = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p1".into(),
                text_offset: 2,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter").unwrap(),
                node: "p1".into(),
                text_offset: 6,
            },
        };
        let highlight =
            StoredHighlight::with_note("book-a".into(), vec![range], "text".into(), None);
        let id = highlight.id.clone();
        store.insert(&highlight).unwrap();

        let mut loaded = new_store(&repository);
        assert_eq!(loaded.for_book("book-a").len(), 1);
        assert!(loaded.for_book("book-b").is_empty());
        assert!(loaded.remove(&id).unwrap());
        assert!(new_store(&repository).for_book("book-a").is_empty());
    }

    #[test]
    fn annotation_note_is_normalized_and_persisted() {
        let repository = MemoryRepository::default();
        let mut store = new_store(&repository);
        let highlight = StoredHighlight::with_note(
            "book-a".into(),
            Vec::new(),
            "quote".into(),
            Some("  my note  ".into()),
        );
        store.insert(&highlight).unwrap();

        assert_eq!(
            new_store(&repository).for_book("book-a")[0].note.as_deref(),
            Some("my note")
        );
    }

    #[test]
    fn annotation_note_can_be_updated() {
        let repository = MemoryRepository::default();
        let mut store = new_store(&repository);
        let mut highlight = StoredHighlight::with_note(
            "book-a".into(),
            Vec::new(),
            "quote".into(),
            Some("old".into()),
        );
        store.insert(&highlight).unwrap();
        highlight.note = Some("new".into());

        assert!(store.update(&highlight).unwrap());
        assert_eq!(store.for_book("book-a")[0].note.as_deref(), Some("new"));
    }
}
