use super::*;
use crate::highlights::StoredHighlight;
use crate::preferences::ReadingMode;
use rebook_publication::SourceRange;

fn install_store(reader: &mut DesktopReader) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("torto-thoughts-{}", uuid::Uuid::new_v4()));
    let store =
        rebook_app_core::sync::SyncStore::open_at(path.join("notes.sqlite"), "test").unwrap();
    reader.highlight_store = crate::highlights::HighlightStore::from_repository(store);
    path
}

fn insert(reader: &mut DesktopReader, id: &str, at: u64, ranges: Vec<SourceRange>) {
    let thought = StoredHighlight {
        id: id.to_owned(),
        book_id: reader.book_id.clone(),
        ranges,
        quote: format!("Source text for {id}"),
        note: Some(format!("Note {id}")),
        created_at: at,
    };
    reader.highlight_store.insert(&thought).unwrap();
    reader.highlights.push(thought);
}

fn key(key: egui::Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        })
        .collect()
}

fn click(pos: Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(pos), button(true), button(false)]
}

fn page_rect() -> Rect {
    Rect::from_min_size(Pos2::ZERO, Vec2::new(1050.0, 760.0))
}

fn render(
    ctx: &egui::Context,
    reader: &mut DesktopReader,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1450.0, 900.0))),
            predicted_dt: 0.1,
            events,
            ..Default::default()
        },
        |ui| {
            if reader.ui.sidebar_open && reader.ui.sidebar_tab == SidebarTab::Highlights {
                reader.ui(ui, None, false);
                return;
            }
            reader.poll_annotation_edits(ctx);
            reader.reader_input(ctx, false);
            if reader.is_focus_mode() {
                reader.focus_data_indicator_overlays(ctx, page_rect(), ctx.content_rect(), 1050.0);
            }
            reader.thought_popup_overlay(ui.ctx(), page_rect(), ctx.content_rect().right());
            reader.highlight_delete_dialog(ctx);
        },
    );
    output.textures_delta.clear();
    assert!(output.shapes.iter().all(|shape| {
        !matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains("use of widget ID"))
    }));
    output
}

fn confirm_delete(ctx: &egui::Context, reader: &mut DesktopReader) {
    assert!(reader.annotation_edits.deletion.is_some());
    assert!(!reader.annotation_edits.is_pending());
    let count = reader.highlights.len();
    render(ctx, reader, vec![]);
    let output = render(ctx, reader, vec![]);
    let delete = text_shape(&output, "Delete").visual_bounding_rect().center();
    render(ctx, reader, click(delete));
    assert!(reader.annotation_edits.deletion.is_none());
    settle(ctx, reader);
    assert_eq!(reader.highlights.len(), count - 1);
}

fn settle(ctx: &egui::Context, reader: &mut DesktopReader) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.annotation_edits.is_pending() {
        reader.poll_annotation_edits(ctx);
        assert!(
            Instant::now() < deadline,
            "annotation worker did not finish"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(reader.error.is_none(), "{:?}", reader.error);
}

fn area_rect(ctx: &egui::Context, id: egui::Id) -> Rect {
    ctx.memory(|memory| memory.area_rect(id)).unwrap()
}

fn active(reader: &DesktopReader) -> Option<&str> {
    reader.thought_popup.as_ref().and_then(|p| p.active_id())
}

fn text_shape<'a>(output: &'a egui::FullOutput, value: &str) -> &'a egui::epaint::TextShape {
    output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == value => Some(text),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing text {value:?}"))
}

fn text_color(text: &egui::epaint::TextShape) -> Color32 {
    text.override_text_color.unwrap_or_else(|| {
        let row = &text.galley.rows[0];
        let color = row.visuals.mesh.vertices[row.visuals.glyph_vertex_range.start].color;
        if color == Color32::PLACEHOLDER {
            text.fallback_color
        } else {
            color
        }
    })
}

fn button_rects(output: &egui::FullOutput, icon: Icon) -> Vec<Rect> {
    let mut rects = output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some(icon.name()))
        .filter_map(|(_, node)| node.bounds())
        .map(|b| {
            Rect::from_min_max(
                egui::pos2(b.x0 as f32, b.y0 as f32),
                egui::pos2(b.x1 as f32, b.y1 as f32),
            )
        })
        .collect::<Vec<_>>();
    rects.sort_by(|a, b| a.top().total_cmp(&b.top()));
    rects
}

fn assert_action_geometry(text: &egui::epaint::TextShape, edit: Rect, delete: Rect) {
    assert_eq!(edit.size(), Vec2::splat(crate::ui::SMALL_ICON_BUTTON_SIZE));
    assert_eq!(delete.size(), edit.size());
    assert!(
        (edit.right() - delete.left()).abs() < 0.5,
        "{edit:?} {delete:?}"
    );
    assert_eq!(edit.center().y, delete.center().y);
    let line_center = text.pos.y + text.galley.rows[0].rect().center().y;
    assert!(
        (line_center - edit.center().y).abs() < 1.0,
        "{line_center} {edit:?}"
    );
}

#[test]
fn focus_highlight_merges_partial_cross_paragraph_mark_before_removing_it() {
    let (mut reader, _, target) = crate::reader::semantic_layout::tests::fixture();
    let store_path = install_store(&mut reader);
    let layout = reader.current_scroll_layout().unwrap();
    reader.rebuild_focus_units(&layout);
    let index = reader.focus_units.iter().position(|unit| unit.range == target).unwrap();
    let previous = reader.focus_units[index - 1].range.clone();
    reader.select_focus_unit(index);

    let mut beginning = target.clone();
    beginning.end.text_offset = beginning.start.text_offset + 10;
    let saved = StoredHighlight::with_note(
        reader.book_id.clone(),
        vec![previous.clone(), beginning],
        "Existing cross-paragraph highlight".into(),
        None,
    );
    reader.highlight_store.insert(&saved).unwrap();
    reader.highlights.push(saved.clone());

    let ctx = egui::Context::default();
    assert!(!reader.focus_has_highlight());
    reader.toggle_focus_highlight();
    settle(&ctx, &mut reader);
    assert!(reader.focus_has_highlight());
    assert_eq!(reader.highlights.len(), 1);
    assert_eq!(reader.highlights[0].id, saved.id);
    assert_eq!(reader.highlights[0].ranges, vec![previous, target]);

    reader.toggle_focus_highlight();
    settle(&ctx, &mut reader);
    assert!(reader.highlights.is_empty());
    drop(reader);
    std::fs::remove_dir_all(store_path).unwrap();
}

#[test]
fn focus_thought_indicator_and_keyboard_keep_drafts_and_independent_records() {
    let (mut reader, _, target) = crate::reader::semantic_layout::tests::fixture();
    let store_path = install_store(&mut reader);
    let layout = reader.current_scroll_layout().unwrap();
    reader.rebuild_focus_units(&layout);
    let target_index = reader
        .focus_units
        .iter()
        .position(|unit| unit.range == target)
        .unwrap();
    let previous = reader.focus_units[target_index - 1].range.clone();
    let mut across = target.clone();
    across.end.text_offset = across.start.text_offset + 12;
    insert(&mut reader, "across", 1, vec![previous.clone(), across]);
    insert(&mut reader, "previous", 2, vec![previous]);
    reader.select_focus_unit(target_index);
    let size = page_rect().size();
    reader.scroll_viewport = Some(super::super::ScrollViewportState {
        offset_y: reader.focus_unit_target_offset(size.y).unwrap(),
        size,
    });
    reader.ui.sidebar_open = false;

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    for _ in 0..3 {
        render(&ctx, &mut reader, vec![]);
    }
    let indicator = area_rect(
        &ctx,
        egui::Id::unique(("focus-note-indicator", target_index)),
    );
    render(&ctx, &mut reader, click(indicator.center()));
    assert_eq!(active(&reader), Some("across"));
    assert_eq!(reader.thought_popup.as_ref().unwrap().ids, ["across"]);
    for _ in 0..3 {
        render(&ctx, &mut reader, vec![]);
    }

    let size = page_rect().size();
    let style = reader.reader.style();
    let content_right =
        reading_content_left(size.x, &style) + reading_content_width(size.x, &style);
    assert!(area_rect(&ctx, thought_popup_id()).left() > content_right);

    let tap =
        |reader: &mut DesktopReader, which| render(&ctx, reader, key(which, egui::Modifiers::NONE));
    let plus_alpha = |output: &egui::FullOutput| {
        let popup = area_rect(&ctx, thought_popup_id());
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle)
                    if popup.contains(circle.center) && circle.radius == 15.0 =>
                {
                    Some(circle.fill.a())
                }
                _ => None,
            })
            .unwrap()
    };
    let initial = render(&ctx, &mut reader, vec![]);
    let edit = button_rects(&initial, Icon::Pencil)[0];
    let delete = button_rects(&initial, Icon::X)[0];
    let note = text_shape(&initial, "Note across");
    assert_eq!(text_color(note), palette().text);
    assert_action_geometry(note, edit, delete);
    let dim_plus = plus_alpha(&initial);
    let plus_focused = tap(&mut reader, egui::Key::ArrowUp);
    assert!(reader.thought_popup.as_ref().unwrap().add_focused());
    assert_eq!(
        text_color(text_shape(&plus_focused, "Note across")),
        palette().text.gamma_multiply(0.5)
    );
    assert!(plus_alpha(&plus_focused) > dim_plus);
    reader.refresh_thought_popup(None);
    assert!(reader.thought_popup.as_ref().unwrap().add_focused());
    tap(&mut reader, egui::Key::Delete);
    assert!(!reader.annotation_edits.is_pending());
    tap(&mut reader, egui::Key::ArrowDown);
    assert_eq!(active(&reader), Some("across"));
    tap(&mut reader, egui::Key::ArrowDown);
    assert!(reader.thought_popup.as_ref().unwrap().add_focused());
    tap(&mut reader, egui::Key::Enter);
    assert!(reader.thought_popup.as_ref().unwrap().adding.is_some());
    tap(&mut reader, egui::Key::Escape);
    assert!(reader.thought_popup.as_ref().unwrap().add_focused());
    assert!(reader.thought_popup.as_ref().unwrap().adding.is_none());

    let add = |reader: &mut DesktopReader, text: &str, keyboard| {
        for _ in 0..2 {
            render(&ctx, reader, vec![]);
        }
        if keyboard {
            tap(reader, egui::Key::Enter);
        } else {
            let popup = area_rect(&ctx, thought_popup_id());
            let plus = Pos2::new(popup.center().x, popup.bottom() - 15.0);
            render(&ctx, reader, click(plus));
        }
        assert!(reader.thought_popup.as_ref().unwrap().adding.is_some());
        assert!(reader.thought_popup.as_ref().unwrap().add_focused());
        render(&ctx, reader, vec![]);
        assert!(ctx.text_edit_focused());
        render(&ctx, reader, key(egui::Key::Delete, egui::Modifiers::NONE));
        assert!(reader.thought_popup.as_ref().unwrap().adding.is_some());
        render(&ctx, reader, vec![egui::Event::Text(text.into())]);
        render(&ctx, reader, key(egui::Key::Enter, egui::Modifiers::NONE));
        settle(&ctx, reader);
        assert_eq!(reader.focus_unit_index, target_index);
        assert!(reader.thought_popup.as_ref().unwrap().adding.is_none());
        active(reader).unwrap().to_owned()
    };
    let first_id = add(&mut reader, "First thought", true);
    let new_id = add(&mut reader, "Another thought", false);
    assert_ne!(new_id, first_id);
    let new = reader
        .highlights
        .iter()
        .find(|row| row.id == new_id)
        .unwrap();
    assert_eq!(new.ranges, reader.focus_units[target_index].paint_ranges);
    assert_eq!(new.note.as_deref(), Some("Another thought"));
    assert!(reader.thought_popup.as_ref().unwrap().adding.is_none());

    let output = render(&ctx, &mut reader, vec![]);
    assert_eq!(
        text_color(text_shape(&output, "Another thought")),
        palette().text
    );
    assert_eq!(
        text_color(text_shape(&output, "First thought")),
        palette().text.gamma_multiply(0.5)
    );
    tap(&mut reader, egui::Key::ArrowUp);
    assert_eq!(active(&reader), Some(first_id.as_str()));
    tap(&mut reader, egui::Key::ArrowUp);
    assert_eq!(active(&reader), Some("across"));
    tap(&mut reader, egui::Key::ArrowDown);
    tap(&mut reader, egui::Key::ArrowDown);
    assert_eq!(active(&reader), Some(new_id.as_str()));
    let copied = render(
        &ctx,
        &mut reader,
        key(egui::Key::C, egui::Modifiers::COMMAND),
    );
    assert!(
        copied
            .platform_output
            .commands
            .contains(&egui::OutputCommand::CopyText("Another thought".into()))
    );

    let enter = key(egui::Key::Enter, egui::Modifiers::NONE);
    let editing = render(&ctx, &mut reader, vec![enter[0].clone()]);
    render(&ctx, &mut reader, vec![enter[0].clone()]);
    assert!(
        !reader.annotation_edits.is_pending(),
        "holding Enter must not submit the opened editor"
    );
    render(&ctx, &mut reader, vec![enter[1].clone()]);
    assert!(!editing.shapes.iter().any(
        |shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == "Cancel")
    ));
    tap(&mut reader, egui::Key::Backspace);
    assert!(reader.thought_popup.as_ref().unwrap().editing.is_some());
    assert_eq!(reader.highlights.len(), 4);
    tap(&mut reader, egui::Key::Escape);
    assert_eq!(active(&reader), Some(new_id.as_str()));
    assert_eq!(
        reader
            .highlights
            .iter()
            .find(|row| row.id == new_id)
            .unwrap()
            .note
            .as_deref(),
        Some("Another thought")
    );

    tap(&mut reader, egui::Key::Enter);
    render(&ctx, &mut reader, vec![egui::Event::Text("!".into())]);
    tap(&mut reader, egui::Key::Enter);
    settle(&ctx, &mut reader);
    assert_eq!(active(&reader), Some(new_id.as_str()));
    let row = reader
        .highlights
        .iter()
        .find(|row| row.id == new_id)
        .unwrap();
    assert!(row.note.as_deref().unwrap().contains('!'));
    assert_eq!(row.ranges, reader.focus_units[target_index].paint_ranges);

    tap(&mut reader, egui::Key::Backspace);
    assert!(reader.annotation_edits.deletion.is_some());
    let preview = render(&ctx, &mut reader, vec![]);
    text_shape(&preview, "Delete this thought?");
    tap(&mut reader, egui::Key::Escape);
    assert!(reader.annotation_edits.deletion.is_none());
    assert_eq!(active(&reader), Some(new_id.as_str()));
    assert_eq!(reader.highlights.len(), 4);
    tap(&mut reader, egui::Key::Delete);
    confirm_delete(&ctx, &mut reader);
    assert_eq!(active(&reader), Some(first_id.as_str()));
    tap(&mut reader, egui::Key::Delete);
    confirm_delete(&ctx, &mut reader);
    assert_eq!(active(&reader), Some("across"));
    tap(&mut reader, egui::Key::Delete);
    confirm_delete(&ctx, &mut reader);
    assert!(reader.thought_popup.is_none());
    assert_eq!(reader.highlights.len(), 1);
    assert_eq!(reader.focus_unit_index, target_index);
    reader.select_focus_unit(target_index - 1);
    reader.open_focus_thoughts_or_editor();
    assert_eq!(active(&reader), Some("previous"));
    tap(&mut reader, egui::Key::Escape);
    assert!(reader.thought_popup.is_none());
    std::fs::remove_dir_all(store_path).unwrap();
}

#[test]
fn classic_thought_buttons_edit_and_delete_in_place() {
    let (mut reader, section, _) = crate::reader::semantic_layout::tests::fixture();
    let store_path = install_store(&mut reader);
    reader.reading_mode = ReadingMode::Classic;
    reader.ui.sidebar_open = false;
    let ranges = |start, end| {
        let mut range = section.blocks[0]
            .text_blocks()
            .next()
            .unwrap()
            .source
            .clone()
            .unwrap();
        range.start.text_offset = start;
        range.end.text_offset = end;
        vec![range]
    };
    insert(&mut reader, "left", 1, ranges(0, 10));
    insert(&mut reader, "bridge", 2, ranges(8, 20));
    insert(&mut reader, "right", 3, ranges(18, 28));
    let layout = reader.current_scroll_layout().unwrap();
    reader.scroll_viewport = Some(super::super::ScrollViewportState {
        offset_y: 0.0,
        size: page_rect().size(),
    });
    let hit = |ranges: Vec<SourceRange>| {
        let entry = &layout.pages[0];
        let rect = entry.page.source_rects(&ranges)[0];
        (rect.center().x as f32, layout.content_y(0, rect.y1 as f32))
    };
    let (x, y) = hit(ranges(1, 3));
    reader.finish_text_selection(x, y, false);
    assert_eq!(
        reader.thought_popup.as_ref().unwrap().ids,
        ["left", "bridge", "right"]
    );
    assert!(active(&reader).is_none());

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx.set_theme(egui::Theme::Light);
    let mut output = render(&ctx, &mut reader, vec![]);
    for _ in 0..2 {
        output = render(&ctx, &mut reader, vec![]);
    }
    let notes: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text),
            _ => None,
        })
        .collect();
    let note_texts: Vec<_> = notes
        .iter()
        .filter(|text| text.galley.job.text.starts_with("Note "))
        .collect();
    assert_eq!(
        note_texts.len(),
        3,
        "classic container should show all three notes"
    );
    let rect = area_rect(&ctx, thought_popup_id());
    assert!((rect.width() - 360.0).abs() < 1.0);
    assert!((rect.bottom() - (page_rect().bottom() - 20.0)).abs() < 1.0);
    let edits = button_rects(&output, Icon::Pencil);
    let deletes = button_rects(&output, Icon::X);
    assert_eq!(edits.len(), 3);
    assert_eq!(deletes.len(), 3);
    assert!(button_rects(&output, Icon::Copy).is_empty());
    for ((note, edit), delete) in ["Note left", "Note bridge", "Note right"]
        .into_iter()
        .zip(edits)
        .zip(deletes)
    {
        let text = text_shape(&output, note);
        assert_eq!(text_color(text), CLASSIC_THOUGHT_TEXT);
        assert_action_geometry(text, edit, delete);
    }
    let edit_bridge = |reader: &mut DesktopReader, output: &egui::FullOutput| {
        render(
            &ctx,
            reader,
            click(button_rects(output, Icon::Pencil)[1].center()),
        );
        assert_eq!(
            reader
                .thought_popup
                .as_ref()
                .unwrap()
                .editing
                .as_ref()
                .unwrap()
                .0,
            "bridge"
        );
        render(&ctx, reader, vec![])
    };
    let editing = edit_bridge(&mut reader, &output);
    let note = text_shape(&editing, "Note bridge");
    assert_eq!(text_color(note), CLASSIC_THOUGHT_TEXT);
    let selected = render(
        &ctx,
        &mut reader,
        key(egui::Key::A, egui::Modifiers::COMMAND),
    );
    let selected_text = text_shape(&selected, "Note bridge");
    assert!(
        selected_text.galley.rows[0]
            .visuals
            .mesh
            .vertices
            .iter()
            .any(|vertex| vertex.color == CLASSIC_THOUGHT_SELECTION)
    );
    render(
        &ctx,
        &mut reader,
        key(egui::Key::Backspace, egui::Modifiers::NONE),
    );
    let cleared = render(&ctx, &mut reader, vec![]);
    let hint = text_shape(&cleared, "Write down what you are thinking");
    assert_eq!(text_color(hint), CLASSIC_THOUGHT_HINT);
    assert!(cleared.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::LineSegment { stroke, .. } if stroke.color == CLASSIC_THOUGHT_TEXT
    )));
    render(
        &ctx,
        &mut reader,
        key(egui::Key::Escape, egui::Modifiers::NONE),
    );
    assert!(reader.thought_popup.as_ref().unwrap().editing.is_none());
    let restored = render(&ctx, &mut reader, vec![]);
    text_shape(&restored, "Note bridge");

    edit_bridge(&mut reader, &restored);
    render(
        &ctx,
        &mut reader,
        key(egui::Key::A, egui::Modifiers::COMMAND),
    );
    render(
        &ctx,
        &mut reader,
        vec![egui::Event::Text("Updated bridge".into())],
    );
    render(
        &ctx,
        &mut reader,
        key(egui::Key::Enter, egui::Modifiers::NONE),
    );
    settle(&ctx, &mut reader);
    let saved = render(&ctx, &mut reader, vec![]);
    text_shape(&saved, "Updated bridge");
    render(
        &ctx,
        &mut reader,
        click(button_rects(&saved, Icon::X)[1].center()),
    );
    confirm_delete(&ctx, &mut reader);
    assert_eq!(reader.thought_popup.as_ref().unwrap().ids, ["left"]);

    let (x, y) = hit(ranges(22, 24));
    reader.finish_text_selection(x, y, false);
    assert_eq!(reader.thought_popup.as_ref().unwrap().ids, ["right"]);
    assert!(active(&reader).is_none());
    render(&ctx, &mut reader, vec![]);
    render(&ctx, &mut reader, click(Pos2::new(16.0, 100.0)));
    assert!(reader.thought_popup.is_none());
    reader.finish_text_selection(x, y, false);
    assert!(reader.thought_popup.is_some());
    render(&ctx, &mut reader, vec![]);
    reader.update_scroll_viewport(
        &ctx,
        super::super::ScrollViewportState {
            offset_y: 50.0,
            size: page_rect().size(),
        },
    );
    assert!(reader.thought_popup.is_none());
    reader.scroll_viewport.as_mut().unwrap().offset_y = 0.0;
    reader.finish_text_selection(x, y, false);
    assert!(reader.thought_popup.is_some());
    reader.turn_page(PageDirection::Next);
    assert!(reader.thought_popup.is_none());
    // Reopen the remaining record and delete it through the visible button.
    reader.scroll_viewport.as_mut().unwrap().offset_y = 0.0;
    reader.finish_text_selection(x, y, false);
    let output = render(&ctx, &mut reader, vec![]);
    render(
        &ctx,
        &mut reader,
        click(button_rects(&output, Icon::X)[0].center()),
    );
    confirm_delete(&ctx, &mut reader);
    assert!(reader.thought_popup.is_none());
    std::fs::remove_dir_all(store_path).unwrap();
}

#[test]
fn thought_card_actions_take_only_one_row_inside_the_scroll_area() {
    let ctx = egui::Context::default();
    for available_height in [320.0, 820.0] {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(360.0, available_height),
                )),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let mut action = None;
                        let passive = thought_card(ui, "p", "2232323", false, None, true, AppLanguage::English, &mut action);
                        let active = thought_card(ui, "a", "123123", true, None, true, AppLanguage::English, &mut action);
                        let following = thought_card(ui, "f", "Another card", false, None, true, AppLanguage::English, &mut action);
                        let action_row_height = crate::ui::ICON_BUTTON_SIZE + ui.spacing().item_spacing.y;
                        assert!(active.height() >= passive.height());
                        assert!(
                            active.height() <= passive.height() + action_row_height + 1.0,
                            "the active card should only grow by the height of its buttons, got passive {passive:?}, active {active:?}"
                        );
                        assert!(following.bottom() < ui.clip_rect().bottom());

                        let mut draft = AnnotationDraft { note: "123123".into(), focus_pending: false };
                        let editing = thought_card(ui, "e", "", true, Some(&mut draft), true, AppLanguage::English, &mut action);
                        assert!(
                            editing.height() <= 2.0 * action_row_height + thought_card_frame().total_margin().sum().y + 1.0,
                            "the editor should occupy only its content height, got {editing:?}"
                        );
                    });
                });
            },
        );
        output.textures_delta.clear();
    }
}

#[test]
fn focus_thought_list_stays_to_the_right_when_the_window_narrows() {
    let (mut reader, _, target) = crate::reader::semantic_layout::tests::fixture();
    let layout = reader.current_scroll_layout().unwrap();
    reader.rebuild_focus_units(&layout);
    let target_index = reader
        .focus_units
        .iter()
        .position(|unit| unit.range == target)
        .unwrap();
    reader.select_focus_unit(target_index);
    reader.highlights.push(StoredHighlight::with_note(
        reader.book_id.clone(),
        vec![target],
        "Source".into(),
        Some("A thought with enough text to wrap in a narrow right column".into()),
    ));
    reader.ui.sidebar_open = false;
    let ctx = egui::Context::default();
    let render = |reader: &mut DesktopReader, width: f32| {
        let mut page = Rect::NOTHING;
        for _ in 0..3 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 760.0))),
                    ..Default::default()
                },
                |ui| page = reader.ui(ui, None, false).rect,
            );
            output.textures_delta.clear();
        }
        page
    };

    reader.open_focus_thoughts_or_editor();
    assert!(reader.thought_popup.is_some());
    for width in [1550.0, 1120.0, 720.0, 1550.0] {
        let canvas = render(&mut reader, width);
        let popup = area_rect(&ctx, thought_popup_id());
        let style = reader.reader.style();
        let settled_content_right = canvas.left()
            + reading_content_left(canvas.width(), &style)
            + reading_content_width(canvas.width(), &style);
        let visible_content_right = (canvas.left()
            + reader.preview_content_left(canvas.width())
            + reading_content_width(reader.reader.viewport().width as f32, &style))
        .min(canvas.right());
        assert!(
            popup.left()
                >= settled_content_right.max(visible_content_right) + FOCUS_OVERLAY_GAP - 1.0,
            "popup {popup:?} overlaps the body in {canvas:?} at window width {width}"
        );
        assert!(
            popup.right() <= width - FOCUS_OVERLAY_INSET + 1.0,
            "{popup:?}"
        );
        assert!(popup.width() >= FOCUS_NOTE_MIN_WIDTH - 1.0, "{popup:?}");
        if width == 720.0 {
            assert!(
                popup.left() >= canvas.right(),
                "the narrow layout reserves its own right column"
            );
        } else {
            assert!(
                canvas.right() >= width - 16.0,
                "the existing gutter fits the list"
            );
        }
        if width == 1120.0 {
            assert!(
                popup.width() < 220.0,
                "the list should fit the existing narrower gutter"
            );
        }
    }

    reader.close_thought_popup();
    let canvas = render(&mut reader, 720.0);
    assert!(
        canvas.right() >= 720.0 - 16.0,
        "closing returns the reserved width to the reader"
    );
}

#[test]
fn classic_thought_container_keeps_its_width_and_centered_half_width_divider() {
    let (mut reader, _, target) = crate::reader::semantic_layout::tests::fixture();
    reader.reading_mode = ReadingMode::Classic;
    reader.highlights = ["First", "Second"]
        .map(|note| {
            StoredHighlight::with_note(
                reader.book_id.clone(),
                vec![target.clone()],
                "Source".into(),
                Some(note.into()),
            )
        })
        .into();
    let thought = reader.highlights[0].id.clone();
    reader.open_sidebar_thoughts(&thought);
    let ctx = egui::Context::default();
    let midpoint = page_rect().center().x;
    for width in [1050.0, 310.0] {
        let page = Rect::from_center_size(page_rect().center(), Vec2::new(width, 760.0));
        let mut divider = None;
        for _ in 0..3 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1450.0, 900.0))),
                    predicted_dt: 0.1,
                    ..Default::default()
                },
                |ui| reader.thought_popup_overlay(ui.ctx(), page, ctx.content_rect().right()),
            );
            output.textures_delta.clear();
            divider = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::LineSegment { points, stroke } if stroke.color.a() == 36 => {
                    Some((*points, *stroke))
                }
                _ => None,
            });
        }
        let area = area_rect(&ctx, thought_popup_id());
        assert_eq!(area.width(), CLASSIC_THOUGHT_WIDTH);
        assert_eq!(area.center().x, midpoint);
        let ([left, right], stroke) = divider.expect("one divider between the two thoughts");
        let inner_width =
            CLASSIC_THOUGHT_WIDTH - classic_thought_container_frame().total_margin().sum().x;
        assert_eq!(stroke.width, 1.0);
        assert!((right.x - left.x - inner_width * 0.5).abs() < 0.5);
        assert!(((left.x + right.x) * 0.5 - midpoint).abs() < 0.5);
    }
}

#[test]
fn sidebar_corner_and_context_menu_confirm_only_the_targeted_record() {
    check_sidebar_deletion(false);
    check_sidebar_deletion(true);
}

fn check_sidebar_deletion(pinned: bool) {
    let (mut reader, _, range) = crate::reader::semantic_layout::tests::fixture();
    let path = install_store(&mut reader);
    reader.ui.sidebar_open = true;
    reader.ui.sidebar_pinned = pinned;
    if pinned {
        reader.reading_mode = ReadingMode::Classic;
    }
    reader.ui.sidebar_motion = super::super::Motion::settled(1.0);
    reader.ui.sidebar_tab = SidebarTab::Highlights;
    let quote = "A long highlighted selection with many words ".repeat(12);
    let plain = StoredHighlight::with_note(
        reader.book_id.clone(),
        vec![range.clone()],
        quote.trim().into(),
        None,
    );
    reader.highlight_store.insert(&plain).unwrap();
    reader.highlights.push(plain);
    insert(&mut reader, "thought", 2, vec![range]);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let draw = |reader: &mut DesktopReader, events| render(&ctx, reader, events);
    draw(&mut reader, vec![]);
    let initial = draw(&mut reader, vec![]);
    let pos = text_shape(&initial, quote.trim())
        .visual_bounding_rect()
        .center();
    let badge = |output: &egui::FullOutput| {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Circle(circle) if circle.radius == 7.5 => Some(circle.center),
            _ => None,
        })
    };
    assert_eq!(badge(&initial), None);
    let hovered = draw(&mut reader, vec![egui::Event::PointerMoved(pos)]);
    assert_eq!(
        text_shape(&hovered, quote.trim()).visual_bounding_rect(),
        text_shape(&initial, quote.trim()).visual_bounding_rect()
    );
    let corner = badge(&hovered).expect("hover shows the corner button");
    let outside = corner + Vec2::new(6.0, -3.0);
    let moved = draw(&mut reader, vec![egui::Event::PointerMoved(outside)]);
    assert_eq!(badge(&moved), Some(corner));
    draw(&mut reader, click(outside));
    assert!(reader.annotation_edits.deletion.is_some());
    assert!(reader.selected_highlight_id.is_none());
    let preview = draw(&mut reader, vec![]);
    text_shape(&preview, "Delete this highlight?");
    let excerpt = preview
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text)
                if text.galley.job.text == quote.trim() && text.pos.x > SIDEBAR_WIDTH =>
            {
                Some(text)
            }
            _ => None,
        })
        .unwrap();
    assert!(excerpt.galley.elided);
    assert_eq!(excerpt.galley.rows.len(), 3);
    let cancel = text_shape(&preview, "Cancel")
        .visual_bounding_rect()
        .center();
    if pinned {
        draw(&mut reader, key(egui::Key::Enter, egui::Modifiers::NONE));
    } else {
        draw(&mut reader, click(cancel));
    }
    assert!(reader.annotation_edits.deletion.is_none());
    assert_eq!(reader.highlights.len(), 2);
    draw(&mut reader, vec![]);
    let mut right = click(pos);
    for event in &mut right {
        if let egui::Event::PointerButton { button, .. } = event {
            *button = egui::PointerButton::Secondary;
        }
    }
    draw(&mut reader, right);
    assert!(egui::Popup::is_any_open(&ctx));
    let menu = draw(&mut reader, vec![]);
    let remove = text_shape(&menu, "Delete").visual_bounding_rect().center();
    draw(&mut reader, click(remove));
    assert!(reader.selected_highlight_id.is_none());
    assert!(!egui::Popup::is_any_open(&ctx));
    confirm_delete(&ctx, &mut reader);
    assert_eq!(reader.highlights[0].id, "thought");
    assert_eq!(
        reader.highlight_store.for_book(&reader.book_id),
        reader.highlights
    );
    draw(&mut reader, vec![]);
    let output = draw(&mut reader, vec![]);
    let note = text_shape(&output, "Note thought")
        .visual_bounding_rect()
        .center();
    let hovered = draw(&mut reader, vec![egui::Event::PointerMoved(note)]);
    draw(&mut reader, click(badge(&hovered).unwrap()));
    let preview = draw(&mut reader, vec![]);
    text_shape(&preview, "Delete this thought?");
    assert!(reader.thought_popup.is_none());
    for text in ["Note thought", "Source text for thought"] {
        assert!(preview.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.job.text == text && t.pos.x > SIDEBAR_WIDTH)));
    }
    reader.highlights[0].note = Some("Changed by sync".into());
    draw(&mut reader, vec![]);
    assert!(reader.annotation_edits.deletion.is_none());
    assert!(!reader.annotation_edits.is_pending());
    std::fs::remove_dir_all(path).unwrap();
}
