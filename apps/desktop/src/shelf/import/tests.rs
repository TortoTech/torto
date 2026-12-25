use super::*;
use crate::library::LocalLibrary;
use std::fs;

#[test]
fn format_filters_match_reader_extensions_only_and_preserve_choices() {
    let default = Formats::from_saved(&[]);
    assert_eq!(default.saved(), ["EPUB", "PDF"]);
    let all = Formats([true; GROUPS.len()]);
    let saved = all.saved();
    for (i, extensions) in [
        "EPUB",
        "pDf",
        "mobi azw azw3",
        "FB2 fbZ fb2.zip",
        "cbz",
        "txt",
        "chm",
        "lit",
    ]
    .iter()
    .enumerate()
    {
        let single = Formats::from_saved(&saved[i..=i]);
        for ext in extensions.split_whitespace() {
            let name = format!("Book.{ext}");
            assert!(single.matches(Path::new(&name)));
            assert_eq!(default.matches(Path::new(&name)), i < 2);
        }
    }
    for name in ["book.zip", "book.html", "files", "book.epub.bak"] {
        assert!(!all.matches(Path::new(name)));
    }
    let full = "/Users/读者/文档/一/二/三/四/我的书库";
    let short = middle_ellipsis(full, |s| s.chars().count() <= 11);
    assert_eq!(short, "/User…/我的书库");
}

#[test]
fn recursive_import_skips_links_and_bad_books_and_commits_before_cancellation() {
    let root = std::env::temp_dir().join(format!("torto-batch-{}", uuid::Uuid::new_v4()));
    let lib_path = root.join("library");
    let mut library = LocalLibrary::load_from(lib_path.clone()).unwrap();
    let source = root.join("书库");
    let nested = source.join("Author/Book");
    fs::create_dir_all(&nested).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/smoke/fixtures.mjs");
    assert!(
        std::process::Command::new("node")
            .arg(script)
            .arg(&nested)
            .status()
            .unwrap()
            .success()
    );
    let epub = nested.join("startup.epub");
    let pdf = nested.join("startup.pdf");
    fs::copy(&epub, source.join("copy.EPUB")).unwrap();
    fs::write(source.join("broken.epub"), b"not an archive").unwrap();
    fs::write(source.join("ignore.txt"), b"not requested").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&source, nested.join("cycle")).unwrap();
        std::os::unix::fs::symlink(&epub, source.join("alias.epub")).unwrap();
    }
    let stop = AtomicBool::new(false);
    let mut visits = 0;
    let report = run(
        library.begin_import_batch(),
        Source::Folder(source.clone(), Formats::from_saved(&[])),
        &stop,
        None,
        |done, total, _| {
            assert_eq!(total, 4);
            assert_eq!(done, visits);
            visits += 1;
        },
    )
    .unwrap();
    assert_eq!(visits, 5);
    assert_eq!(
        (report.added.len(), report.failed, report.duplicates),
        (2, 1, 1)
    );
    library.adopt_imports(report.added);
    assert_eq!(LocalLibrary::load_from(lib_path).unwrap().books().len(), 2);
    let repeat = run(
        library.begin_import_batch(),
        Source::Files(vec![epub.clone(), pdf.clone()].into()),
        &stop,
        None,
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(repeat.duplicates, 2);

    let other = root.join("partial");
    let fresh = LocalLibrary::load_from(other.clone()).unwrap();
    let report = run(
        fresh.begin_import_batch(),
        Source::Files(vec![epub, pdf].into()),
        &stop,
        None,
        |done, _, _| {
            if done == 1 {
                stop.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    assert!(report.cancelled);
    assert_eq!(report.added.len(), 1);
    assert_eq!(LocalLibrary::load_from(other).unwrap().books().len(), 1);
    assert!(scan(&source, Formats::from_saved(&[]), &stop, &mut 0).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn dialog_requires_a_folder_and_a_format_and_closes_on_escape() {
    use egui::{Event, Key, Modifiers, PointerButton, RawInput, Rect, Shape};
    let ctx = egui::Context::default();
    let mut state = ImportState::default();
    state.dialog = Some(FolderDialog {
        folder: None,
        formats: Formats::from_saved(&[]),
    });
    let draw = |state: &mut ImportState, events| {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(720., 520.))),
                events,
                ..Default::default()
            },
            |_| state.modal(&ctx, AppLanguage::English),
        );
        output.textures_delta.clear();
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    Rect::from_min_size(t.pos, t.galley.size()),
                )),
                _ => None,
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    draw(&mut state, vec![]);
    draw(&mut state, vec![]);
    let buttons = draw(&mut state, vec![]);
    assert!(buttons["EPUB"].left() < buttons["PDF"].left());
    assert!(buttons["Cancel"].right() < buttons["Import"].left());
    let click = |state: &mut ImportState, label: &str| {
        let pos = buttons[label].center();
        for pressed in [true, false] {
            draw(
                state,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    };
    click(&mut state, "Import");
    assert!(!state.batch_pending());
    state.dialog.as_mut().unwrap().folder = Some(PathBuf::from("/books"));
    click(&mut state, "EPUB");
    click(&mut state, "PDF");
    assert!(!state.dialog.as_ref().unwrap().formats.any());
    click(&mut state, "Import");
    assert!(!state.batch_pending());
    click(&mut state, "TXT");
    click(&mut state, "Import");
    assert!(state.batch_pending());
    draw(
        &mut state,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(!state.visible());
}

#[test]
fn plus_menu_opens_the_form_or_the_native_file_picker() {
    use egui::{Event, Modifiers, PointerButton, RawInput, Rect, Shape};
    for (label, folder) in [("Import from folder", true), ("Import from files", false)] {
        let ctx = egui::Context::default();
        let mut state = ImportState::default();
        let shortcuts = crate::preferences::ShortcutPreferences::default();
        let draw = |state: &mut ImportState, events| {
            let mut button = egui::Pos2::ZERO;
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(720., 520.))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let plus = crate::ui::small_icon_button(ui, Icon::Plus);
                    button = plus.rect.center();
                    if !state.visible() {
                        state.menu(&plus, AppLanguage::English, &shortcuts.import_books);
                    }
                    state.modal(&ctx, AppLanguage::English);
                },
            );
            output.textures_delta.clear();
            let item = output.shapes.into_iter().find_map(|s| match s.shape {
                Shape::Text(t) if t.galley.text() == label => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()).center())
                }
                _ => None,
            });
            (button, item)
        };
        let click = |state: &mut ImportState, pos| {
            for pressed in [true, false] {
                draw(
                    state,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        let (plus, _) = draw(&mut state, vec![]);
        click(&mut state, plus);
        draw(&mut state, vec![]);
        let (_, item) = draw(&mut state, vec![]);
        click(&mut state, item.expect("menu item visible"));
        draw(&mut state, vec![]);
        assert_eq!(state.dialog.is_some(), folder);
        assert_eq!(
            matches!(state.task.active(), Some(Request::PickFiles)),
            !folder
        );
        assert!(!egui::Popup::is_any_open(&ctx));
    }
}
