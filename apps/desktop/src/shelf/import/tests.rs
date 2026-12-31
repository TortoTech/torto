use super::*;
use crate::library::LocalLibrary;
use std::fs;

fn run_test(
    batch: LibraryImportBatch,
    source: Source,
    cancel: &AtomicBool,
    progress: impl FnMut(usize, usize, &Path),
) -> crate::library::LibraryResult<Report> {
    let root = Path::new("");
    let job = run(batch, source, cancel, progress);
    match job.publish(root, None, &crate::sync::SyncSettings::new_device())? {
        Published::Local(report) => Ok(report),
        _ => unreachable!(),
    }
}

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
        "MD markdown mdz md.zip markdown.zip",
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
    let report = run_test(
        library.begin_import_batch(),
        Source::Folder(source.clone(), Formats::from_saved(&[]), None),
        &stop,
        |done, total, _| {
            assert_eq!(total, 4);
            assert_eq!(done, visits);
            visits += 1;
        },
    )
    .unwrap();
    assert_eq!(visits, 5);
    assert_eq!(
        (report.added.len(), report.failures.len(), report.duplicates),
        (2, 1, 1)
    );
    library.adopt_imports(report.added);
    assert_eq!(LocalLibrary::load_from(lib_path).unwrap().books().len(), 2);
    let repeat = run_test(
        library.begin_import_batch(),
        Source::Files(vec![epub.clone(), pdf.clone()].into()),
        &stop,
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(repeat.duplicates, 2);

    let other = root.join("partial");
    let fresh = LocalLibrary::load_from(other.clone()).unwrap();
    let report = run_test(
        fresh.begin_import_batch(),
        Source::Files(vec![epub, pdf].into()),
        &stop,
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
    assert!(scan(&source, Formats::from_saved(&[]), &stop, &mut Report::default()).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn dialog_requires_a_folder_and_a_format_and_closes_on_escape() {
    use egui::{Event, Key, Modifiers, PointerButton, RawInput, Rect, Shape};
    let ctx = egui::Context::default();
    let mut state = ImportState::default();
    state.dialog = Some(FolderDialog {
        destination: None,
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
            |_| state.modal(&ctx, AppLanguage::English, &[], &mut None),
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
                        state.menu(&plus, AppLanguage::English, &shortcuts.import_books, None);
                    }
                    state.modal(&ctx, AppLanguage::English, &[], &mut None);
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

#[test]
fn local_import_finishes_during_full_sync_and_queues_another_pass() {
    use crate::shelf::{SyncTask, SyncTaskMessage};
    use crate::sync::{SyncMode, SyncReport, SyncSettings};
    use sha2::{Digest, Sha256};

    let root = std::env::temp_dir().join(format!("torto-interleaved-{}", uuid::Uuid::new_v4()));
    let data = root.join("library");
    let library = LocalLibrary::load_from(data.clone()).unwrap();
    let mut feature = ShelfFeature::new(library, Arc::from([]));
    feature.local_store = Some(SyncStore::open_at(root.join("sync.sqlite3"), "test").unwrap());
    let full = SyncMode::Full {
        force_statistics: false,
    };
    feature.sync.schedule.started(full);
    let sync_id = feature.sync.task.begin(SyncTask {
        mode: full,
        password: String::new(),
        settings: SyncSettings::new_device(),
        books: vec![],
    });
    feature.sync.task.take_pending().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatch = |feature: &mut ShelfFeature| {
        let tx = tx.clone();
        feature.spawn_import(&runtime, move |msg| tx.send(msg).unwrap());
    };
    let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let local = root.join("local.txt");
    fs::write(&local, "Local book").unwrap();
    feature.imports.start(Source::Files(vec![local].into()));
    dispatch(&mut feature);
    while feature.imports.visible() {
        feature.complete_import(next());
        dispatch(&mut feature);
    }
    assert_eq!(feature.shelf.library.books().len(), 1);
    assert!(feature.sync.task.in_flight(sync_id).is_some());

    // A downloaded book and the terminal sync event arrive back-to-back.
    let cache = root.join("cloud.partial");
    let content = b"A different book".to_vec();
    fs::write(&cache, &content).unwrap();
    let id = format!("{:x}", Sha256::digest(&content));
    let book = crate::library::RemoteLibraryBook {
        id: id.clone(),
        content_sha256: id,
        content,
        file_name: "cloud.txt".into(),
        title: "From cloud".into(),
        authors: vec![],
        added_at: 1,
        cover: None,
    };
    let staged = LibraryImportBatch::from_remote(&data, book).unwrap();
    feature.complete_import(TaskResult {
        id: sync_id,
        result: Ok(Event::Ready(Commit::Download(staged, cache.clone(), 1))),
    });
    dispatch(&mut feature);
    feature.complete_sync(SyncTaskMessage {
        id: sync_id,
        result: Ok(SyncReport::default()),
        rate_limit: None,
    });
    assert!(feature.sync.task.is_pending());
    feature.complete_import(next());
    assert!(!feature.sync.task.is_pending());
    assert!(!cache.exists());
    assert_eq!(feature.shelf.library.books().len(), 2);
    assert_eq!(LocalLibrary::load_from(data).unwrap().books().len(), 2);
    assert_eq!(
        feature.sync.schedule.next(Instant::now(), 0, None),
        Some(full)
    );
    drop(feature);
    drop(runtime);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn removal_after_download_planning_is_not_undone_by_a_late_commit() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("library");
    let mut library = LocalLibrary::load_from(data.clone()).unwrap();
    let store = SyncStore::open_at(root.path().join("sync.sqlite3"), "test").unwrap();
    let source = root.path().join("book.txt");
    let content = b"One book".to_vec();
    fs::write(&source, &content).unwrap();
    let id = format!("{:x}", Sha256::digest(&content));
    let remote = crate::library::RemoteLibraryBook {
        id: id.clone(),
        content_sha256: id.clone(),
        content,
        file_name: "book.txt".into(),
        title: "Cloud".into(),
        authors: vec![],
        added_at: 1,
        cover: None,
    };
    let download = LibraryImportBatch::from_remote(&data, remote).unwrap();
    let cache = root.path().join("cached.partial");
    fs::write(&cache, b"partial").unwrap();
    library.import_for_open(&source).unwrap();
    assert!(library.remove(&id).unwrap());
    store.set_book_present(&id, false).unwrap();
    let job = Commit::Download(download, cache.clone(), 1);
    let result = job
        .publish(&data, Some(store), &crate::sync::SyncSettings::new_device())
        .unwrap();
    assert!(matches!(result, Published::Download(added, _) if added.is_empty()));
    assert!(!cache.exists());
    assert!(LocalLibrary::load_from(data).unwrap().books().is_empty());
    assert_eq!(fs::read(&source).unwrap(), b"One book");
}

#[test]
fn prepared_local_batch_takes_priority_over_pending_cloud_writes() {
    let root = tempfile::tempdir().unwrap();
    let library = LocalLibrary::load_from(root.path().to_owned()).unwrap();
    let mut state = ImportState::default();
    state.enqueue(
        1,
        Commit::stage_cover(root.path(), "book".into(), b"cover").unwrap(),
    );
    state.enqueue(
        2,
        Commit::Local(library.begin_import_batch(), Report::default()),
    );
    assert!(matches!(
        state.queue.pop_front(),
        Some((2, Commit::Local(..)))
    ));
    assert!(matches!(
        state.queue.pop_front(),
        Some((1, Commit::Cover(..)))
    ));
}

#[test]
fn package_is_one_book_and_never_scanned_for_embedded_files() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("Book.EPUB");
    fs::create_dir_all(package.join("META-INF")).unwrap();
    fs::write(package.join("META-INF/container.xml"), "").unwrap();
    fs::write(package.join("embedded.pdf"), "").unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        scan(dir.path(), Formats::from_saved(&[]), &cancel, &mut Report::default()),
        [package]
    );
    assert!(
        scan(
            dir.path(),
            Formats::from_saved(&["PDF".into()]),
            &cancel,
            &mut Report::default()
        )
        .is_empty()
    );
}

#[test]
fn partial_import_shows_a_result_but_duplicates_alone_do_not() {
    let root = tempfile::tempdir().unwrap();
    let library = LocalLibrary::load_from(root.path().join("library")).unwrap();
    let mut feature = ShelfFeature::new(library, Arc::from([]));
    let valid = root.path().join("valid.txt");
    let invalid = root.path().join("broken.epub");
    fs::write(&valid, "Book text").unwrap();
    fs::write(&invalid, b"invalid").unwrap();
    let import = |feature: &mut ShelfFeature, paths: Vec<PathBuf>| {
        let source = Source::Files(paths.into());
        let stop = Arc::new(AtomicBool::new(false));
        let report = run_test(
            feature.shelf.library.begin_import_batch(),
            source.clone(),
            &stop,
            |_, _, _| {},
        ).unwrap();
        feature.finish_local(Request::Import(source, stop), report);
    };
    import(&mut feature, vec![invalid, valid.clone()]);
    assert_eq!(feature.shelf.library.books().len(), 1);
    assert!(feature.imports.problem.take().is_some());
    import(&mut feature, vec![valid]);
    assert!(!feature.imports.visible());
}

#[test]
fn folder_group_uses_only_committed_books_even_after_cancel_or_a_concurrent_download() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let store = SyncStore::open_at(dir.path().join("state.sqlite"), "test").unwrap();
    let other = store.create_book_group("Other").unwrap();
    let group = store.create_book_group("Economics").unwrap();
    let mut library = LocalLibrary::load_from(root.clone()).unwrap();
    let source = dir.path().join("folder");
    fs::create_dir(&source).unwrap();
    let existing = source.join("1.txt");
    let concurrent = source.join("2.txt");
    let new = source.join("3.txt");
    fs::write(&existing, "Already grouped").unwrap();
    fs::write(&concurrent, "Published while scanning").unwrap();
    fs::write(&new, "New to this group").unwrap();
    fs::write(source.join("4.txt"), "New to this group").unwrap();
    let (old, _) = library.import_for_open(&existing).unwrap();
    store.set_books_group(&[old.id.clone()], Some(&other.id)).unwrap();
    let stop = AtomicBool::new(false);
    let source = Source::Folder(source, Formats::from_saved(&["TXT".into()]), Some((&group).into()));
    let job = run(library.begin_import_batch(), source, &stop, |_, _, _| {});
    let (download, _) = library.import_for_open(&concurrent).unwrap();
    store.set_books_group(&[download.id.clone()], Some(&other.id)).unwrap();
    let Published::Local(report) = job.publish(&root, Some(store.clone()), &crate::sync::SyncSettings::new_device()).unwrap()
        else { panic!() };
    assert_eq!(report.duplicates, 3);
    assert_eq!(report.added.len(), 1);
    assert!(report.summary(AppLanguage::English).contains("Economics"));
    let assigned = store.book_group_map().unwrap();
    assert_eq!(assigned[&old.id], other.id);
    assert_eq!(assigned[&download.id], other.id);
    assert_eq!(assigned[&report.added[0].id], group.id);

    let source = dir.path().join("cancel");
    fs::create_dir(&source).unwrap();
    for n in 0..4 {
        fs::write(source.join(format!("{n}.txt")), format!("Cancel after two {n}")).unwrap();
    }
    let job = run(library.begin_import_batch(),
        Source::Folder(source, Formats::from_saved(&["TXT".into()]), Some((&group).into())),
        &stop, |done, _, _| { if done == 2 { stop.store(true, Ordering::Relaxed); } });
    let Published::Local(report) = job.publish(&root, Some(store.clone()), &crate::sync::SyncSettings::new_device()).unwrap()
        else { panic!() };
    assert!(report.cancelled);
    assert_eq!(report.added.len(), 2);
    let assigned = store.book_group_map().unwrap();
    assert!(report.added.iter().all(|book| assigned.get(&book.id) == Some(&group.id)));
}

#[test]
fn folder_import_status_applies_only_to_new_books_and_never_uses_a_group_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let store = SyncStore::open_at(dir.path().join("state.sqlite"), "test").unwrap();
    let named_group = store.create_book_group("Finished").unwrap();
    let import = |destination| {
        let library = LocalLibrary::load_from(root.clone()).unwrap();
        let job = run(
            library.begin_import_batch(),
            Source::Folder(source.clone(), Formats::from_saved(&["TXT".into()]), Some(destination)),
            &AtomicBool::new(false),
            |_, _, _| {},
        );
        let Published::Local(report) = job.publish(&root, Some(store.clone()), &crate::sync::SyncSettings::new_device()).unwrap()
            else { panic!() };
        assert!(report.failures.is_empty() && !report.group_failed);
        report
    };
    let add = |name: &str| fs::write(source.join(name), format!("{name} {}", dir.path().display())).unwrap();
    add("original.txt");
    let original = import((&named_group).into()).added.remove(0).id;
    add("later.txt");
    let later = import(ImportDestination::ToRead);
    assert_eq!(later.duplicates, 1);
    assert!(later.summary(AppLanguage::English).contains("To Read"));
    add("finished.txt");
    let done = import(ImportDestination::Finished);
    assert_eq!(done.duplicates, 2);
    assert!(done.summary(AppLanguage::English).contains("Finished"));
    assert!(import(ImportDestination::ToRead).added.is_empty());
    let snapshot = store.to_read_states().unwrap();
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot[0].enabled && snapshot[0].book_id == later.added[0].id);
    let finished = crate::statistics::finished_book_ids().unwrap();
    assert!(finished.contains(&done.added[0].id));
    assert!(!finished.contains(&original) && !finished.contains(&later.added[0].id));
    let assigned = store.book_group_map().unwrap();
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[&original], named_group.id);
}

#[test]
fn folder_groups_once_and_reimport_does_not_move_books_or_wake_sync() {
    check_grouped_folder_import(2);
}

#[test]
#[ignore = "writes and reimports 1,024 files to exercise large folders"]
fn large_folder_group_import() {
    check_grouped_folder_import(64);
}

fn check_grouped_folder_import(books_per_folder: usize) {
    let total = 16 * books_per_folder;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let store = SyncStore::open_at(dir.path().join("state.sqlite"), "test").unwrap();
    let target = store.create_book_group("Archive").unwrap();
    let other = store.create_book_group("Archive").unwrap();
    let source = dir.path().join("source");
    for i in 0..16 {
        let folder = source.join(format!("volume-{i}"));
        fs::create_dir_all(&folder).unwrap();
        for j in 0..books_per_folder {
            fs::write(folder.join(format!("{j}.txt")), format!("Volume {i}, book {j}")).unwrap();
        }
    }
    let import = |group: &BookGroupState| {
        let library = LocalLibrary::load_from(root.clone()).unwrap();
        let job = run(
            library.begin_import_batch(),
            Source::Folder(source.clone(), Formats::from_saved(&["TXT".into()]), Some(group.into())),
            &AtomicBool::new(false),
            |_, _, _| {},
        );
        let result = job.publish(&root, Some(store.clone()), &crate::sync::SyncSettings::new_device()).unwrap();
        let Published::Local(report) = result else { panic!() };
        assert!(report.failures.is_empty() && !report.group_failed);
        report
    };
    let wake = store.wake();
    let before = wake.snapshot().library;
    let first = import(&target);
    assert_eq!(first.added.len(), total);
    // One membership write and one group assignment, independent of the count.
    assert_eq!(wake.snapshot().library, before + 2);
    let second = import(&other);
    assert_eq!(second.duplicates, total);
    assert!(second.added.is_empty());
    assert_eq!(wake.snapshot().library, before + 2);
    let assigned = store.book_group_map().unwrap();
    assert_eq!(assigned.len(), total);
    assert!(first.added.iter().all(|book| assigned.get(&book.id) == Some(&target.id)));
}

#[test]
fn deleted_import_group_does_not_undo_the_import_or_report_a_book_failure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    let store = SyncStore::open_at(dir.path().join("state.sqlite"), "test").unwrap();
    let group = store.create_book_group("Private group").unwrap();
    let library = LocalLibrary::load_from(root.clone()).unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("book.txt"), "Still on the shelf").unwrap();
    let job = run(library.begin_import_batch(),
        Source::Folder(source, Formats::from_saved(&["TXT".into()]), Some((&group).into())),
        &AtomicBool::new(false), |_, _, _| {});
    store.delete_book_group(&group.id).unwrap();
    let Published::Local(report) = job.publish(&root, Some(store.clone()), &crate::sync::SyncSettings::new_device()).unwrap()
        else { panic!() };
    assert!(report.group_failed && report.failures.is_empty());
    assert_eq!(LocalLibrary::load_from(root).unwrap().books().len(), 1);
    assert!(store.book_group_map().unwrap().is_empty());
    let summary = report.summary(AppLanguage::English);
    assert!(summary.contains("Could not add"));
    assert!(!summary.contains(&group.name));
}
