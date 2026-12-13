use super::{Palette, apply_visuals};
use egui::{
    Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, TextEdit, text::CCursor,
};

#[test]
fn drag_and_select_all_preserve_input_text_colors() {
    for palette in [Palette::light(), Palette::dark()] {
        for multiline in [false, true] {
            let ctx = Context::default();
            apply_visuals(&ctx, &palette);
            let mut text = if multiline {
                "笔记 ABC\n第二行 text"
            } else {
                "搜索 Chapter 10"
            }
            .to_owned();
            let len = text.chars().count();
            let mut frame = |events| {
                let mut edit = None;
                ctx.run_ui(
                    RawInput {
                        events,
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        let field = if multiline {
                            TextEdit::multiline(&mut text).text_color(palette.muted)
                        } else {
                            TextEdit::singleline(&mut text)
                        };
                        edit = Some(field.show(ui));
                    },
                )
                .drop_without_applying_deltas();
                edit.unwrap()
            };
            let initial = frame(vec![]);
            let at = |index| {
                initial.galley_pos
                    + initial
                        .galley
                        .pos_from_cursor(CCursor::new(index))
                        .center()
                        .to_vec2()
            };
            let button = |pos: Pos2, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let check = |edit: &egui::text_edit::TextEditOutput, expected| {
                let range = edit
                    .state
                    .cursor
                    .char_range()
                    .unwrap()
                    .as_sorted_char_range();
                assert_eq!(range.start.0..range.end.0, expected);
                assert_eq!(edit.galley.rows.len(), initial.galley.rows.len());
                for (row, original) in edit.galley.rows.iter().zip(&initial.galley.rows) {
                    let vertices = &row.visuals.mesh.vertices;
                    let glyphs = original.visuals.glyph_vertex_range.clone();
                    assert!(!glyphs.is_empty());
                    assert_eq!(
                        vertices[glyphs.clone()],
                        original.visuals.mesh.vertices[glyphs]
                    );
                    assert!(vertices.iter().any(|v| v.color == palette.selection_fill));
                }
            };
            let (start, end) = (at(1), at(len - 1));
            frame(vec![Event::PointerMoved(start), button(start, true)]);
            check(&frame(vec![Event::PointerMoved(end)]), 1..len - 1);
            check(&frame(vec![button(end, false)]), 1..len - 1);
            check(
                &frame(vec![Event::Key {
                    key: Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                }]),
                0..len,
            );
        }
    }
}
