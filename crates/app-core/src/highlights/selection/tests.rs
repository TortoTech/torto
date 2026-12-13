use super::*;
use crate::sync::SyncStore;
use rebook_publication::*;

struct Source {
    book: Book,
    section: Section,
}
impl BookSource for Source {
    fn book(&self) -> &Book {
        &self.book
    }
    fn parse_section(&self, _: usize) -> Result<Section, PublicationError> {
        Ok(self.section.clone())
    }
    fn resource(&self, _: &PublicationUrl) -> Result<Resource, PublicationError> {
        unreachable!()
    }
}
fn source() -> Source {
    let item = SpineItem {
        id: SpineItemId::new("chapter").unwrap(),
        href: PublicationUrl::parse("chapter.xhtml").unwrap(),
        media_type: "application/xhtml+xml".into(),
        linear: true,
        properties: vec![],
    };
    let mut section=rebook_html::parse_section("<html><body><p>0123456789abcdefghijklmnopqrstuv</p><p>甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉</p></body></html>",&item,|_|None).unwrap();
    for (block, name) in section.blocks.iter_mut().zip(["p2", "p10"]) {
        let text = block.text_blocks_mut().next().unwrap();
        let range = text.source.as_mut().unwrap();
        range.start.node = name.into();
        range.end.node = name.into();
    }
    Source {
        book: Book {
            id: PublicationId::new("book").unwrap(),
            metadata: Metadata::default(),
            cover: None,
            sections: vec![item],
            table_of_contents: vec![],
        },
        section,
    }
}
fn range(node: &str, start: u64, end: u64) -> SourceRange {
    let anchor = SourceAnchor {
        spine: SpineItemId::new("chapter").unwrap(),
        node: node.into(),
        text_offset: start,
    };
    SourceRange {
        start: anchor.clone(),
        end: SourceAnchor {
            text_offset: end,
            ..anchor
        },
    }
}
fn highlight(id: &str, ranges: Vec<SourceRange>, at: u64, note: Option<&str>) -> StoredHighlight {
    StoredHighlight {
        id: id.into(),
        book_id: "book".into(),
        ranges,
        quote: id.into(),
        note: note.map(str::to_owned),
        created_at: at,
    }
}
struct Db {
    root: std::path::PathBuf,
    store: SyncStore,
}
impl Db {
    fn new(device: &str) -> Self {
        let root = std::env::temp_dir().join(format!("torto-selection-{}", Uuid::new_v4()));
        Self {
            store: SyncStore::open_at(root.join("store.sqlite"), device).unwrap(),
            root,
        }
    }
}
impl Drop for Db {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn overlap_union_is_atomic_keeps_old_id_and_sync_tombstones_prevent_resurrection() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    store
        .save_selection(
            &source,
            highlight("old", vec![range("p2", 2, 8)], 1, None),
            SelectionAction::Add,
        )
        .unwrap();
    store
        .save_selection(
            &source,
            highlight("second", vec![range("p2", 12, 18)], 2, None),
            SelectionAction::Add,
        )
        .unwrap();
    let stale = db.store.annotations_for_book("book").unwrap();
    let rows = store
        .save_selection(
            &source,
            highlight("bridge", vec![range("p2", 6, 14)], 3, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "old");
    assert_eq!(rows[0].created_at, 1);
    assert_eq!(rows[0].ranges, vec![range("p2", 2, 18)]);
    assert_eq!(rows[0].quote, "23456789abcdefgh");
    let snapshot = db.store.reading_snapshot("book").unwrap().1;
    assert!(
        snapshot
            .annotations
            .iter()
            .any(|a| a.id == "second" && a.deleted_at.is_some())
    );
    let peer = Db::new("b");
    peer.store.merge_annotations(&snapshot.annotations).unwrap();
    peer.store.merge_annotations(&stale).unwrap();
    let peer_rows = peer.store.annotations_for_book("book").unwrap();
    assert_eq!(peer_rows.len(), 1);
    assert_eq!(peer_rows[0].ranges, rows[0].ranges);
    let revision = db.store.reading_snapshot("book").unwrap().0;
    assert_eq!(
        store
            .save_selection(&source, rows[0].clone(), SelectionAction::Add)
            .unwrap(),
        rows
    );
    assert_eq!(
        db.store.reading_snapshot("book").unwrap().0,
        revision,
        "saving an existing highlight is idempotent"
    );
    assert!(
        store
            .save_selection(&source, rows[0].clone(), SelectionAction::Remove(HighlightMatch::Contains))
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .save_selection(&source, rows[0].clone(), SelectionAction::Remove(HighlightMatch::Contains))
            .unwrap()
            .is_empty(),
        "stale Remove never creates a new highlight"
    );
}

#[test]
fn overlaps_close_transitively_but_adjacent_and_different_nodes_do_not_overlap() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    for (id, start, end, at) in [("a", 0, 5, 3), ("b", 4, 10, 2), ("c", 9, 15, 1)] {
        db.store
            .insert_highlight(&highlight(id, vec![range("p2", start, end)], at, None))
            .unwrap();
    }
    let rows = store
        .save_selection(
            &source,
            highlight("d", vec![range("p2", 14, 20)], 4, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].ranges, vec![range("p2", 0, 20)]);
    let rows = store
        .save_selection(
            &source,
            highlight("adjacent", vec![range("p2", 20, 25)], 5, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows.len(), 2);
    let rows = store
        .save_selection(
            &source,
            highlight("other-node", vec![range("p10", 0, 10)], 6, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(same_ranges(
        &[range("p2", 0, 10), range("p2", 10, 20)],
        &[range("p2", 0, 20)]
    ));
}

#[test]
fn cross_paragraph_union_keeps_source_order_and_unicode_offsets() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    store
        .save_selection(
            &source,
            highlight("old", vec![range("p2", 2, 12)], 1, None),
            SelectionAction::Add,
        )
        .unwrap();
    let rows = store
        .save_selection(
            &source,
            highlight("new", vec![range("p2", 8, 32), range("p10", 0, 5)], 2, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows[0].ranges, vec![range("p2", 2, 32), range("p10", 0, 5)]);
    assert_eq!(
        rows[0].quote,
        "23456789abcdefghijklmnopqrstuv\n\n甲乙丙丁戊"
    );
    let inside = highlight("selection", vec![range("p2", 28, 32), range("p10", 0, 2)], 3, None);
    assert!(has_highlight(&rows, &inside.ranges, HighlightMatch::Contains));
    assert!(store.save_selection(&source, inside, SelectionAction::Remove(HighlightMatch::Contains))
        .unwrap().is_empty());
}

#[test]
fn containment_requires_one_plain_highlight_to_cover_the_entire_selection() {
    let rows = vec![
        highlight("first", vec![range("p2", 0, 5), range("p2", 5, 10)], 1, None),
        highlight("second", vec![range("p2", 10, 15)], 2, None),
        highlight("thought", vec![range("p2", 0, 20)], 3, Some("A thought")),
    ];
    assert!(has_highlight(&rows, &[range("p2", 2, 8)], HighlightMatch::Contains));
    assert!(!has_highlight(&rows, &[range("p2", 8, 12)], HighlightMatch::Contains));
    assert!(!has_highlight(&rows, &[range("p2", 8, 10), range("p2", 10, 12)], HighlightMatch::Contains));
    assert!(!has_highlight(&rows, &[range("p2", 16, 19)], HighlightMatch::Contains));
    assert!(!has_highlight(&rows, &[], HighlightMatch::Contains));
}

#[test]
fn overlap_removal_deletes_complete_records_and_keeps_unrelated_highlights_and_thoughts() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    let cross_ranges = vec![range("p2", 15, 32), range("p10", 0, 5)];
    for row in [
        highlight("cross", cross_ranges.clone(), 1, None),
        highlight("another", vec![range("p10", 10, 15)], 2, None),
        highlight("outside", vec![range("p2", 5, 15)], 3, None),
        highlight("touching", vec![range("p10", 18, 20)], 4, None),
        highlight("thought", cross_ranges, 5, Some("A thought")),
    ] {
        db.store.insert_highlight(&row).unwrap();
    }
    let focus = highlight("focus", vec![range("p10", 0, 18)], 6, None);
    let before = db.store.highlights_for_book("book").unwrap();
    assert!(has_highlight(&before, &focus.ranges, HighlightMatch::Overlaps));
    assert!(!has_highlight(&before, &focus.ranges, HighlightMatch::Contains));
    let remaining = store
        .save_selection(&source, focus, SelectionAction::Remove(HighlightMatch::Overlaps))
        .unwrap();
    assert_eq!(remaining.len(), 3);
    for id in ["outside", "touching", "thought"] {
        assert!(remaining.iter().any(|row| row.id == id));
    }
}

#[test]
fn focus_toggle_merges_partial_highlights_then_removes_the_entire_merged_record() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    db.store
        .insert_highlight(&highlight("cross", vec![range("p2", 15, 32), range("p10", 0, 5)], 1, None))
        .unwrap();
    let focus = highlight("focus", vec![range("p10", 0, 20)], 2, None);
    let merged = store.save_selection(&source, focus.clone(), SelectionAction::Toggle).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].id, "cross");
    assert_eq!(merged[0].ranges, vec![range("p2", 15, 32), range("p10", 0, 20)]);
    assert!(has_highlight(&merged, &focus.ranges, HighlightMatch::Contains));
    assert!(store.save_selection(&source, focus, SelectionAction::Toggle).unwrap().is_empty());
}

#[test]
fn note_records_and_concurrent_edits_are_never_lost() {
    let db = Db::new("a");
    let source = source();
    let store = HighlightStore::from_repository(db.store.clone());
    let a = highlight("mark", vec![range("p2", 0, 5)], 1, None);
    store
        .save_selection(&source, a.clone(), SelectionAction::Add)
        .unwrap();
    for (id, text) in [("note1", "First thought"), ("note2", "Second thought")] {
        store
            .save_selection(
                &source,
                highlight(id, a.ranges.clone(), 2, Some(text)),
                SelectionAction::Add,
            )
            .unwrap();
    }
    let before = db.store.highlights_for_book("book").unwrap();
    db.store
        .update_annotation_note("note1", Some("Changed on another connection".into()))
        .unwrap();
    assert!(
        !db.store
            .apply_selection_edit("book", &before, &["note1".into()], None)
            .unwrap(),
        "a stale editor cannot remove a concurrent note edit"
    );
    let rows = store
        .save_selection(&source, a, SelectionAction::Remove(HighlightMatch::Contains))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|a| a.note.is_some()));
    assert!(
        rows.iter()
            .any(|a| a.note.as_deref() == Some("Changed on another connection"))
    );
}

#[test]
fn generated_math_does_not_shift_source_offsets_when_expanding_a_highlight() {
    let db = Db::new("a");
    let mut source = source();
    let text = source.section.blocks[0].text_blocks_mut().next().unwrap();
    let original = crate::search::text_block_text(text);
    let run = |s: &str| {
        Inline::Text(TextRun {
            text: s.into(),
            style: TextStyle::default(),
            link: None,
        })
    };
    text.content = vec![
        run(&original[..16]),
        Inline::Math(MathRun {
            original: None,
            source: rebook_publication::MathSource::from_latex("x^2".into()),
            display: false,
            size_scale: 1.0,
        }),
        run(&original[16..]),
    ];
    let store = HighlightStore::from_repository(db.store.clone());
    store
        .save_selection(
            &source,
            highlight("left", vec![range("p2", 12, 17)], 1, None),
            SelectionAction::Add,
        )
        .unwrap();
    let rows = store
        .save_selection(
            &source,
            highlight("right", vec![range("p2", 16, 22)], 2, None),
            SelectionAction::Add,
        )
        .unwrap();
    assert_eq!(rows[0].ranges, vec![range("p2", 12, 22)]);
    assert_eq!(rows[0].quote, "cdefghijkl");
}

#[test]
fn thought_clusters_follow_transitive_overlap_and_split_after_removal() {
    let left = highlight("left", vec![range("p2", 0, 6)], 2, Some("Left"));
    let bridge = highlight(
        "bridge",
        vec![range("p2", 4, 9), range("p10", 1, 6)],
        1,
        Some("Across paragraphs"),
    );
    let right = highlight("right", vec![range("p10", 5, 10)], 2, Some("Right"));
    let adjacent = highlight("adjacent", vec![range("p10", 10, 15)], 0, Some("Adjacent"));
    let underline = highlight("underline", vec![range("p10", 0, 20)], 0, None);
    let mut rows = vec![
        adjacent.clone(),
        underline,
        right.clone(),
        left.clone(),
        bridge.clone(),
    ];

    assert_eq!(
        overlapping_thought_cluster(&rows, "left"),
        vec![bridge.clone(), left.clone(), right.clone()]
    );
    assert_eq!(
        overlapping_thoughts_for_ranges(&rows, &[range("p10", 2, 3)]),
        vec![bridge, left.clone(), right.clone()]
    );
    assert!(overlapping_thoughts_for_ranges(&rows, &[]).is_empty());

    rows.retain(|row| row.id != "bridge");
    assert_eq!(overlapping_thought_cluster(&rows, "left"), vec![left]);
    assert_eq!(
        overlapping_thoughts_for_ranges(&rows, &[range("p10", 7, 12)]),
        vec![adjacent, right]
    );
}
