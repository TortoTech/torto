use super::*;
use egui::{Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Shape};

fn text_center(output: &FullOutput, label: &str) -> Pos2 {
    output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.job.text == label => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing label: {label}"))
}

struct Window {
    ctx: Context,
    feature: ShelfFeature,
    time: f64,
    width: f32,
    dir: tempfile::TempDir,
}

impl Window {
    fn new() -> Self {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.families.insert(
            egui::FontFamily::Name(egui_commonmark_backend::STRONG_FONT_FAMILY.into()),
            fonts.families[&egui::FontFamily::Proportional].clone(),
        );
        ctx.set_fonts(fonts);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let library = LocalLibrary::load_from(dir.path().join("library")).unwrap();
        let mut feature = ShelfFeature::new(library, Arc::from([]));
        feature.language = AppLanguage::English;
        feature.statistics = Default::default();
        feature.shelf.sidebar_expanded = true;
        feature.shelf.list_view = false;
        feature.shelf.active_filter = ShelfFilter::All;
        feature.shelf.nav_history = vec![ShelfNavEntry::Shelf(ShelfFilter::All)];
        feature.shelf.nav_cursor = 0;
        Self {
            ctx,
            feature,
            time: 0.0,
            width: 1180.0,
            dir,
        }
    }

    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.time += 0.1;
        let mut out = self.ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 740.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ui| self.feature.ui(ui, false),
        );
        out.textures_delta.clear();
        out
    }

    fn click(&mut self, pos: Pos2, button: PointerButton) -> FullOutput {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(vec![])
    }

    fn escape(&mut self) {
        self.frame(vec![Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            modifiers: Modifiers::NONE,
            repeat: false,
        }]);
    }
}

#[test]
fn both_import_buttons_open_the_same_menu_without_navigating() {
    let mut w = Window::new();
    let out = w.frame(vec![]);
    let import = text_center(&out, "Import");
    let stats = text_center(&out, "Statistics");
    let menu = w.click(import, PointerButton::Primary);
    text_center(&menu, "Import from files");
    text_center(&menu, "Import from folder");
    w.escape();
    assert!(!egui::Popup::is_any_open(&w.ctx));
    w.click(stats, PointerButton::Primary);
    assert!(w.feature.statistics.open && w.feature.shelf.sidebar_expanded);

    let quick = pos2(
        SIDEBAR_WIDTH - 24.0,
        window_chrome::HEIGHT + title_center_y(),
    );
    let menu = w.click(quick, PointerButton::Primary);
    text_center(&menu, "Import from files");
    let folder = text_center(&menu, "Import from folder");
    let modal = w.click(folder, PointerButton::Primary);
    text_center(&modal, "File formats");
    assert!(w.feature.imports.visible());
    w.escape();
    assert!(!w.feature.imports.visible());
    assert!(w.feature.statistics.open);
    w.feature.nav_back();
    assert!(!w.feature.statistics.open);
    assert!(w.feature.shelf.sidebar_expanded);
    w.feature.nav_forward();
    assert!(w.feature.statistics.open);
    w.frame(vec![Event::PointerGone]);
    for _ in 0..8 {
        w.frame(vec![]);
    }
    let out = w.frame(vec![]);
    assert_eq!(
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
        Duration::MAX
    );
}

#[test]
fn group_rows_have_distinct_targets_and_deleted_filters_leave_no_stale_history() {
    let mut w = Window::new();
    let db = SyncStore::open_at(w.dir.path().join("groups.sqlite3"), "sidebar").unwrap();
    let first = db.create_book_group("First").unwrap();
    let second = db.create_book_group("Second").unwrap();
    let id = second.id.clone();
    w.feature.shelf.groups = vec![first, second];
    let out = w.frame(vec![]);
    let built_in = text_center(&out, "To Read");
    w.click(built_in, PointerButton::Secondary);
    assert!(!egui::Popup::is_any_open(&w.ctx));
    let group = text_center(&out, "Second");
    assert!((group.y - text_center(&out, "First").y - row_height() - 1.0).abs() < 1.0);
    w.click(group, PointerButton::Primary);
    assert_eq!(
        w.feature.shelf.active_filter,
        ShelfFilter::Group(id.clone())
    );
    let menu = w.click(group, PointerButton::Secondary);
    text_center(&menu, "Rename");
    let delete = text_center(&menu, "Delete");
    w.click(delete, PointerButton::Primary);
    assert!(
        matches!(&w.feature.shelf.group_dialog, Some(GroupDialogState::Delete { id: target, .. }) if target == &id)
    );
    w.escape();
    assert!(w.feature.shelf.group_dialog.is_none());
    w.feature.navigate(ShelfNavEntry::Statistics);
    w.feature.shelf.groups.pop();
    w.feature.validate_group_filter();
    assert_eq!(w.feature.shelf.active_filter, ShelfFilter::All);
    w.feature.nav_back();
    assert!(!w.feature.statistics.open && !w.feature.can_nav_back());
    assert!(w.feature.can_nav_forward());
}

#[test]
fn overlay_and_multi_selection_do_not_change_the_wide_sidebar_setting() {
    let mut w = with_books();
    w.width = 720.0;
    w.frame(vec![]);
    pick_first_book(&mut w);
    assert!(w.feature.shelf.has_selection());
    w.feature.shelf.toggle_sidebar(true);
    for _ in 0..5 {
        w.frame(vec![]);
    }
    w.escape();
    assert!(!w.feature.shelf.overlay_open && w.feature.shelf.has_selection());
    w.feature.shelf.toggle_sidebar(true);
    for _ in 0..5 {
        w.frame(vec![]);
    }
    let out = w.frame(vec![]);
    let to_read = text_center(&out, "To Read");
    w.click(to_read, PointerButton::Primary);
    assert!(!w.feature.shelf.overlay_open && !w.feature.shelf.has_selection());
    assert_eq!(w.feature.shelf.active_filter, ShelfFilter::ToRead);
    w.width = 1180.0;
    let out = w.frame(vec![]);
    text_center(&out, "Torto");
    assert!(w.feature.shelf.sidebar_visible(false));
}

#[test]
fn toolbar_keeps_one_row_and_a_thirty_point_content_gap() {
    let ctx = Context::default();
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        for width in [480.0, 570.0, 720.0, 998.0, 1400.0] {
            let page = Rect::from_min_size(pos2(0.0, window_chrome::HEIGHT), vec2(width, 700.0));
            for lang in [AppLanguage::English, AppLanguage::SimplifiedChinese] {
                let header = PageHeader::new(ui, page, lang, false);
                assert_eq!(header.title.center().y, page.top() + title_center_y());
                assert!(header.title.is_positive() && !header.title.intersects(header.search));
                assert!(
                    header.search.width() > 64.0 && header.search.right() < header.import.left()
                );
                for control in [header.search, header.import, header.views] {
                    assert!(page.contains_rect(control));
                    assert_eq!(control.center().y, header.title.center().y);
                    assert!(notice_offset().y > control.bottom());
                }
                assert!(header.views.left() > header.import.right());
                assert_eq!(
                    header.views.right(),
                    page.right() - (header.title.left() - page.left())
                );
                assert_eq!(
                    header.content.top() + f32::from(COVER_INSET) - header.import.bottom(),
                    30.0
                );
                let stats = PageHeader::new(ui, page, lang, true);
                assert_eq!(stats.content.top() - stats.title.bottom(), 30.0);
            }
        }
    });
    output.textures_delta.clear();
}

#[test]
fn statistics_offsets_only_the_period_buttons_and_keeps_their_full_height() {
    let mut w = Window::new();
    w.feature.statistics.open();
    assert_eq!(w.feature.statistics.period_button_top_inset(), 0.0);
    w.feature.statistics.apply_shelf_snapshot(Default::default());
    let out = w.frame(vec![]);
    let week = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == "Week" => Some(s.clip_rect),
            _ => None,
        })
        .expect("period selector");
    let title_bottom = window_chrome::HEIGHT + title_center_y() + toolbar_height() / 2.;
    assert_eq!(week.top() - title_bottom, 30.0 - 10.0);
    assert_eq!(week.height(), 32.0);
    w.feature.statistics.shelf_snapshot_failed("Unavailable".into());
    assert_eq!(w.feature.statistics.period_button_top_inset(), 0.0);
}

#[test]
fn last_uncheck_closes_toolbar_and_the_next_click_opens_the_book() {
    let mut w = with_books();
    let selected = pick_first_book(&mut w);
    let first = badges(&selected, Color32::BLACK)[0];
    let second = badges(&selected, Color32::WHITE)[0];
    let two = w.click(second, PointerButton::Primary);
    text_center(&two, "2 selected");
    let one = w.click(first, PointerButton::Primary);
    text_center(&one, "1 selected");
    let empty = w.click(second, PointerButton::Primary);
    assert!(!w.feature.shelf.has_selection());
    assert!(w.feature.take_launch().is_none());
    assert!(badges(&empty, Color32::BLACK).is_empty());
    assert_eq!(badges(&empty, Color32::WHITE), vec![second]);
    for frame in [&selected, &empty] {
        assert!(!frame.shapes.iter().any(
            |s| matches!(&s.shape, Shape::Text(t) if matches!(t.galley.text(),"Select"|"Cancel"))
        ));
    }
    assert!(
        !empty
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text()=="Select all"))
    );
    w.click(pos2(360., 205.), PointerButton::Primary);
    assert!(w.feature.take_launch().is_some());
}

#[test]
fn deselect_all_or_filtering_out_the_selection_leaves_multi_select() {
    let mut w = with_books();
    let selection = pick_first_book(&mut w);
    let all = w.click(
        text_center(&selection, "Select all"),
        PointerButton::Primary,
    );
    w.click(text_center(&all, "Deselect all"), PointerButton::Primary);
    assert!(!w.feature.shelf.has_selection());
    // egui keeps the last interaction position for the PointerGone frame.
    w.frame(vec![Event::PointerGone]);
    let idle = w.frame(vec![]);
    assert!(badges(&idle, Color32::WHITE).is_empty());
    assert!(badges(&idle, Color32::BLACK).is_empty());
    pick_first_book(&mut w);
    assert!(w.feature.shelf.has_selection());
    w.feature.shelf.query = "no matching books".into();
    w.frame(vec![]);
    assert!(!w.feature.shelf.has_selection());
    assert!(w.feature.take_launch().is_none());
}

#[test]
fn new_group_accepts_typing_and_queues_a_single_edit() {
    let mut w = Window::new();
    let out = w.frame(vec![]);
    let caption = text_center(&out, "Groups");
    w.click(
        pos2(SIDEBAR_WIDTH - 24.0, caption.y),
        PointerButton::Primary,
    );
    assert!(matches!(
        w.feature.shelf.group_dialog,
        Some(GroupDialogState::Create { .. })
    ));
    let edited = w.frame(vec![Event::Text("Science".into())]);
    let field = w.ctx.read_response(w.ctx.memory(|m| m.focused()).unwrap()).unwrap();
    assert_eq!(field.rect.height(), 36.0);
    w.click(text_center(&edited, "Save"), PointerButton::Primary);
    assert!(w.feature.shelf.group_dialog.is_none());
    let edits: Vec<_> = w
        .feature
        .shelf_edits
        .iter()
        .filter(|e| matches!(e, ShelfEdit::EditGroup(_)))
        .collect();
    assert_eq!(edits.len(), 1);
    let store = SyncStore::open_at(w.dir.path().join("test.sqlite3"), "test").unwrap();
    edits[0].apply(Some(&store)).unwrap();
    assert_eq!(store.list_book_groups().unwrap()[0].name, "Science");
}

#[test]
fn rename_group_selects_the_existing_name_and_accepts_enter() {
    let mut w = Window::new();
    w.feature.shelf.group_dialog = Some(GroupDialogState::Rename {
        id: "group-id".into(),
        name: "旧分组 📖".into(),
    });
    w.frame(vec![]);
    w.frame(vec![]);
    w.frame(vec![Event::Text("Science".into())]);
    w.frame(vec![Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        modifiers: Modifiers::NONE,
        repeat: false,
    }]);
    assert!(w.feature.shelf.group_dialog.is_none());
    assert!(w.feature.shelf_edits.iter().any(|e| matches!(
        e, ShelfEdit::EditGroup(GroupDialogState::Rename { id, name })
            if id == "group-id" && name == "Science"
    )));
}

#[test]
fn page_keeps_both_left_corners_without_a_sidebar_dot() {
    let mut w = Window::new();
    for expanded in [true, false] {
        w.feature.shelf.sidebar_expanded = expanded;
        for _ in 0..8 {
            w.frame(vec![]);
        }
        let out = w.frame(vec![]);
        let left = if expanded { SIDEBAR_WIDTH } else { 0.0 };
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect.left() == left && r.rect.top() == window_chrome::HEIGHT
            && r.corner_radius.nw == 12 && r.corner_radius.sw == 12)));
        let dot = out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Circle(c)
            if c.center.y < window_chrome::HEIGHT && c.fill == Color32::from_rgb(0,132,255))
        });
        assert!(!dot);
    }
}

#[test]
fn statistics_title_tracks_the_centered_report_at_any_width() {
    let ctx = Context::default();
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        for width in [480., 800., 1240., 1800.] {
            let page = Rect::from_min_size(pos2(242., 44.), vec2(width, 768.));
            let layout = PageHeader::new(ui, page, AppLanguage::English, true);
            let report = crate::statistics::content_rect(layout.content);
            assert_eq!(layout.title.left(), report.left());
            assert_eq!(layout.title.right(), report.right());
            assert_eq!(report.center().x, page.center().x);
        }
    });
    output.textures_delta.clear();
}

fn with_books() -> Window {
    let mut w = Window::new();
    let books = (0..12)
        .map(|n| {
            let path = w.dir.path().join(format!("sample-{n}.txt"));
            std::fs::write(
                &path,
                format!("Chapter {n}\n\nTesting the selection toolbar {n}."),
            )
            .unwrap();
            path
        })
        .collect::<Vec<_>>();
    w.feature.shelf.library.import_files(&books).unwrap();
    w.feature.local_store =
        Some(SyncStore::open_at(w.dir.path().join("shelf.sqlite3"), "test").unwrap());
    for _ in 0..3 {
        w.frame(vec![]);
    }
    w
}

fn badges(frame: &FullOutput, fill: Color32) -> Vec<Pos2> {
    frame
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Circle(c) if c.radius == 10. && c.fill == fill => Some(c.center),
            _ => None,
        })
        .collect()
}

fn pick_first_book(w: &mut Window) -> FullOutput {
    let x = if w.width <= OVERLAY_BREAKPOINT {
        100.
    } else {
        360.
    };
    let hover = w.frame(vec![Event::PointerMoved(pos2(x, 205.))]);
    let dots = badges(&hover, Color32::WHITE);
    assert_eq!(dots.len(), 1);
    w.click(dots[0], PointerButton::Primary)
}

fn check_more_menu_source(w: &mut Window, button: Pos2, book: Pos2, radius: f32, fill: Color32) {
    let active = |frame: &FullOutput| {
        frame.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Circle(c) if c.center == button && c.radius == radius && c.fill == fill
        ))
    };
    for (pos, mouse, from_button) in [
        (button, PointerButton::Primary, true),
        (book, PointerButton::Secondary, false),
    ] {
        let menu = w.click(pos, mouse);
        let item = text_center(&menu, "Open in new window");
        let reveal = text_center(&menu, reveal_label(AppLanguage::English));
        assert!(item.y < reveal.y && reveal.y < text_center(&menu, "Add to To Read").y);
        text_center(&menu, "Remove from shelf");
        let inside = w.frame(vec![Event::PointerMoved(item)]);
        assert!(egui::Popup::is_any_open(&w.ctx));
        assert_eq!(active(&inside), from_button);
        assert!(w.feature.take_launch().is_none());
        assert!(!w.feature.shelf.has_selection());
        w.click(reveal, PointerButton::Primary);
        let path = w.feature.pending_reveal.take().expect("queued a reveal");
        let books = w.feature.shelf_list();
        assert_eq!(path, books.books[0].path);
        assert_ne!(path.file_name().unwrap(), books.books[0].file_name.as_str());
        assert!(w.feature.take_launch().is_none());
        assert!(!w.feature.shelf.has_selection());
        let closed = w.frame(vec![Event::PointerMoved(pos2(4., 4.))]);
        assert!(!egui::Popup::is_any_open(&w.ctx));
        assert!(!active(&closed));
    }
}

#[test]
fn missing_local_book_shows_a_transient_error_without_opening_reader() {
    let mut w = with_books();
    let path = w.feature.shelf_list().books[0].path.clone();
    std::fs::remove_file(&path).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (wake, events) = std::sync::mpsc::channel();
    w.feature.reveal_job.start(
        &runtime,
        move || FileReveal::run(path),
        move || wake.send(()).unwrap(),
    );
    events.recv_timeout(Duration::from_secs(5)).unwrap();
    w.feature.poll_background();
    assert_eq!(
        w.feature.shelf.error.as_deref(),
        Some("Local book file not found")
    );
    assert!(w.feature.shelf.error_dismiss_at.is_some());
    assert!(w.feature.take_launch().is_none());
}

#[test]
fn grid_more_opens_the_book_menu_and_disappears_during_selection() {
    let mut w = with_books();
    let dots = |out: &FullOutput| {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Circle(c) if c.radius == 1.25 => Some(c.center),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(dots(&w.frame(vec![])).is_empty());
    let card = pos2(360., 205.);
    let hover = w.frame(vec![Event::PointerMoved(card)]);
    let points = dots(&hover);
    assert_eq!(points.len(), 3);
    let more = points[1];
    let badge = badges(&hover, Color32::WHITE)[0];
    assert_eq!(more.x, badge.x);
    assert!(more.y < badge.y);
    let p = palette();
    let idle_fill = p.background.gamma_multiply(0.65);
    assert_eq!(badges(&hover, idle_fill), vec![more]);
    let over = w.frame(vec![Event::PointerMoved(more)]);
    let hover_fill = p.background.lerp_to_gamma(p.text, 0.2).gamma_multiply(0.65);
    assert_ne!(idle_fill, hover_fill);
    assert_eq!(badges(&over, hover_fill), vec![more]);
    check_more_menu_source(&mut w, more, card, selection::BADGE_RADIUS, hover_fill);
    let selection = w.click(badge, PointerButton::Primary);
    assert!(w.feature.shelf.has_selection());
    let other = badges(&selection, Color32::WHITE)[0];
    for pos in [more, other] {
        let out = w.frame(vec![Event::PointerMoved(pos)]);
        assert!(dots(&out).is_empty());
    }
    let cleared = w.click(more, PointerButton::Primary);
    assert!(!w.feature.shelf.has_selection());
    assert!(!egui::Popup::is_any_open(&w.ctx));
    assert!(w.feature.take_launch().is_none());
    assert_eq!(dots(&cleared), points);
}

#[test]
fn hover_badge_selects_without_opening_and_toolbar_keeps_confirmation() {
    let mut w = with_books();
    let card = pos2(360., 205.);
    let idle = w.frame(vec![]);
    assert!(badges(&idle, Color32::WHITE).is_empty());
    let hover = w.frame(vec![Event::PointerMoved(card)]);
    let dots = badges(&hover, Color32::WHITE);
    assert_eq!(dots.len(), 1);
    let picked = w.click(dots[0], PointerButton::Primary);
    assert!(w.feature.shelf.has_selection());
    assert_eq!(w.feature.shelf.selected_book_ids.len(), 1);
    assert!(w.feature.take_launch().is_none());
    assert_eq!(badges(&picked, Color32::BLACK), dots);
    assert!(!badges(&picked, Color32::WHITE).is_empty());
    let all = w.click(text_center(&picked, "Select all"), PointerButton::Primary);
    assert_eq!(w.feature.shelf.selected_book_ids.len(), 12);
    let remove = text_center(&all, "Remove from shelf");
    assert!(remove.y > 650.);
    w.click(remove, PointerButton::Primary);
    assert_eq!(
        w.feature
            .shelf
            .batch_remove_confirmation
            .as_ref()
            .unwrap()
            .len(),
        12
    );
    w.escape();
    assert!(w.feature.shelf.batch_remove_confirmation.is_none());
    assert_eq!(w.feature.shelf.selected_book_ids.len(), 12);
    assert_eq!(w.feature.shelf.library.books().len(), 12);
    w.escape();
    assert!(!w.feature.shelf.has_selection());
    assert!(w.feature.shelf.selected_book_ids.is_empty());
    w.click(card, PointerButton::Primary);
    assert!(w.feature.take_launch().is_some());
}

#[test]
fn batch_toolbar_does_not_pass_clicks_to_the_grid_and_keeps_more_actions() {
    let mut w = with_books();
    let picked = pick_first_book(&mut w);
    assert!(!badges(&picked, Color32::WHITE).is_empty());
    let count = text_center(&picked, "1 selected");
    w.click(count, PointerButton::Primary);
    assert_eq!(w.feature.shelf.selected_book_ids.len(), 1);
    let group = w.click(
        text_center(&picked, "Move to group"),
        PointerButton::Primary,
    );
    text_center(&group, "No groups");
    w.escape();
    let more = picked
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Circle(c) if c.radius == 1.5 && c.center.y > 650. => Some(c.center),
            _ => None,
        })
        .unwrap();
    let menu = w.click(more, PointerButton::Primary);
    text_center(&menu, "Mark as finished");
    w.click(text_center(&menu, "Add to To Read"), PointerButton::Primary);
    assert!(
        matches!(w.feature.shelf_edits.back(),Some(ShelfEdit::ToRead(ids,true)) if ids.len()==1)
    );
    assert!(!w.feature.shelf.has_selection());
    assert!(w.feature.take_launch().is_none());
}

fn shelf_header_layout(w: &Window) -> PageHeader {
    let page = Rect::from_min_max(
        pos2(SIDEBAR_WIDTH, window_chrome::HEIGHT),
        pos2(w.width, 740.),
    );
    let mut header = None;
    w.ctx
        .run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w.width, 740.))),
                ..Default::default()
            },
            |ui| header = Some(PageHeader::new(ui, page, AppLanguage::English, false)),
        )
        .textures_delta
        .clear();
    header.unwrap()
}

#[test]
fn shelf_view_switch_keeps_selection_and_list_hover_does_not_move_text() {
    let legacy: crate::preferences::ShelfUiState = serde_json::from_str("{}").unwrap();
    assert!(!legacy.list_view);
    let mut w = with_books();
    let layout = shelf_header_layout(&w);
    let list_button = layout.views.right_center() - vec2(16., 0.);
    let grid_button = layout.views.left_center() + vec2(16., 0.);
    let title = w.feature.shelf_list().books[0].title.clone();
    w.frame(vec![]);
    let idle = w.click(list_button, PointerButton::Primary);
    assert!(w.feature.shelf.list_view);
    assert!(
        w.feature
            .shelf_edits
            .iter()
            .any(|edit| matches!(edit, ShelfEdit::SavePreferences(s) if s.list_view))
    );
    let book = text_center(&idle, &title);
    let boxes = |out: &FullOutput| {
        out.shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Rect(r) if r.rect.size() == Vec2::splat(15.) && r.corner_radius.nw == 4 => {
                    Some(r.rect.center())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(boxes(&idle).is_empty());
    let hover = w.frame(vec![Event::PointerMoved(book)]);
    assert_eq!(text_center(&hover, &title), book);
    assert_eq!(boxes(&hover).len(), 1);
    let check = boxes(&hover)[0];
    assert!(check.x < book.x);
    let multi = w.click(check, PointerButton::Primary);
    text_center(&multi, "1 selected");
    assert!(w.feature.take_launch().is_none());
    assert!(boxes(&multi).len() > 1);
    let grid = w.click(grid_button, PointerButton::Primary);
    assert!(!w.feature.shelf.list_view);
    assert_eq!(badges(&grid, Color32::BLACK).len(), 1);
    let list = w.click(list_button, PointerButton::Primary);
    text_center(&list, "1 selected");
    w.click(check, PointerButton::Primary);
    assert!(!w.feature.shelf.has_selection());
    assert!(w.feature.take_launch().is_none());
    let dots = pos2(
        layout.content.right() - SHELF_SCROLLBAR_GUTTER - 24.,
        check.y,
    );
    check_more_menu_source(&mut w, dots, book, 14., palette().hovered_fill);
    w.click(book, PointerButton::Primary);
    assert!(w.feature.take_launch().is_some());
}

#[test]
fn list_shows_format_below_title_and_keeps_author_in_its_own_column() {
    let mut w = Window::new();
    let sample = w.dir.path().join("book.md");
    std::fs::write(&sample,"---\ntitle: Atlas\nauthor: Ada\npublisher: North Press\ndate: 2021-05-10T00:00:00Z\n---\n\n# Chapter\n\nText.").unwrap();
    w.feature.shelf.library.import_files(&[sample]).unwrap();
    w.feature.shelf.list_view = true;
    w.frame(vec![]);
    let frame = w.frame(vec![]);
    text_center(&frame, "Atlas");
    text_center(&frame, "Ada");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    w.feature
        .publication_info
        .spawn(&runtime, move || tx.send(()).unwrap());
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let wide = w.frame(vec![]);
    let title = text_center(&wide, "Atlas");
    let format = text_center(&wide, "Markdown");
    assert!(format.y > title.y && format.x < text_center(&wide, "Ada").x);
    let author = text_center(&wide, "Ada");
    let publisher = text_center(&wide, "North Press");
    let year = text_center(&wide, "2021");
    assert!(title.x < author.x && author.x < publisher.x && publisher.x < year.x);
    assert!((publisher.y - author.y).abs() < 3.);
    w.width = 480.;
    let small = w.frame(vec![]);
    let title = text_center(&small, "Atlas");
    let author = text_center(&small, "Ada");
    assert!(title.x < author.x && (title.y - author.y).abs() < 3.);
    assert!(text_center(&small, "Markdown · 2021 · North Press").y > title.y);
}

#[test]
fn import_error_shows_local_details_but_only_passes_safe_diagnostics_to_feedback() {
    let mut w = Window::new();
    let path = w.dir.path().join("private-title.epub");
    let error = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "private provider detail");
    w.feature.imports.open_failed(w.feature.language, &path, &error);
    w.frame(vec![]);
    w.frame(vec![]);
    let out = w.frame(vec![]);
    text_center(&out, "Import results");
    text_center(&out, "private-title.epub");
    text_center(&out, "private provider detail");
    w.click(text_center(&out, "Report error log"), PointerButton::Primary);
    assert!(!w.feature.imports.visible());
    let draft = w.feature.take_feedback_request().unwrap();
    assert!(draft.contains("EPUB") && draft.contains("PermissionDenied"));
    assert!(!draft.contains("private"));
    assert!(w.feature.take_feedback_request().is_none());
}

#[test]
fn finished_list_omits_progress_and_reclaims_the_column() {
    let mut w = with_books();
    let mut book = w.feature.shelf.library.books()[0].clone();
    book.title = "Atlas".into();
    book.authors = vec!["Ada".into()];
    let mut row = |width, filter| {
        w.feature.shelf.active_filter = filter;
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(width + list::CHECKBOX_GUTTER, 64.));
        let mut frame = w.ctx.run_ui(
            RawInput { screen_rect: Some(bounds), ..Default::default() },
            |ui| {
                let response = ui.interact(bounds, ui.id(), egui::Sense::hover());
                w.feature.paint_list_row(ui, &book, bounds, &response, false);
            },
        );
        frame.textures_delta.clear();
        frame
    };
    for width in [1144., 740., 450.] {
        let all = row(width, ShelfFilter::All);
        let finished = row(width, ShelfFilter::Finished);
        text_center(&all, "Not started");
        assert!(!finished.shapes.iter().any(|s| matches!(
            &s.shape, Shape::Text(t) if t.galley.job.text == "Not started"
        )));
        text_center(&finished, "Atlas");
        text_center(&finished, "Ada");
        if width == 740. {
            assert!(text_center(&finished, "Ada").x > text_center(&all, "Ada").x);
        }
        if width == 1144. {
            let title = all
                .shapes
                .iter()
                .find(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text == "Atlas"))
                .unwrap();
            assert!((title.clip_rect.width() - 400.).abs() < 1.);
        }
    }
}

#[test]
fn list_selection_rounds_only_the_ends_and_keeps_checkboxes_outside() {
    let mut w = with_books();
    let books = w.feature.shelf_list();
    for index in [1, 2, 3, 5] {
        w.feature.shelf.selected_book_ids.insert(books.books[index].id.clone());
    }
    let row = |i: usize| Rect::from_min_size(pos2(0., i as f32 * 64.), vec2(700., 64.));
    let output = w.ctx.run_ui(RawInput::default(), |ui| {
        for i in 0..7 {
            w.feature.paint_list_background(ui, row(i), &books.books, i, false);
        }
    });
    let mut corners = Vec::new();
    let mut dividers = Vec::new();
    for shape in &output.shapes {
        match &shape.shape {
            Shape::Rect(r) => {
                assert!(r.rect.left() > list::checkbox(row(0)).right());
                let c = r.corner_radius;
                assert_eq!((c.nw, c.sw), (c.ne, c.se));
                corners.push((c.nw, c.sw));
            }
            Shape::LineSegment { points, .. } => dividers.push(points[0].y),
            _ => {}
        }
    }
    assert_eq!(corners, [(12, 0), (0, 0), (0, 12), (12, 12)]);
    assert_eq!(dividers, [row(6).bottom() - 0.5]);
}

fn scroll_books(w: &mut Window, distance: f32) -> FullOutput {
    w.frame(vec![
        Event::PointerMoved(pos2(600., 390.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -distance),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..12 {
        w.frame(vec![]);
    }
    w.frame(vec![])
}

#[test]
fn returning_from_statistics_preserves_the_first_frame_and_stays_still() {
    for list in [false, true] {
        let mut w = with_books();
        w.feature.shelf.list_view = list;
        w.feature.read_activity.apply_snapshot(Default::default());
        let title = w.feature.shelf_list().books[5].title.clone();
        for _ in 0..5 {
            w.frame(vec![]);
        }
        let out = scroll_books(&mut w, 160.);
        let before = text_center(&out, &title);
        assert!((w.feature.shelf.scroll_offset() - 160.).abs() < 1.);
        w.click(text_center(&out, "Statistics"), PointerButton::Primary);
        assert!(w.feature.statistics.open);
        w.feature.nav_back();
        for _ in 0..8 {
            let frame = w.frame(vec![]);
            assert_eq!(text_center(&frame, &title), before);
        }
        w.feature.nav_forward();
        let out = w.frame(vec![]);
        w.click(text_center(&out, "Library"), PointerButton::Primary);
        for _ in 0..6 {
            assert_eq!(text_center(&w.frame(vec![]), &title), before);
        }
        let idle = w.frame(vec![]);
        assert_eq!(
            idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX
        );
        // Deliberate keyboard navigation still reveals the first book.
        w.frame(vec![Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: None,
            pressed: true,
            modifiers: Modifiers::NONE,
            repeat: false,
        }]);
        for _ in 0..6 {
            w.frame(vec![]);
        }
        assert_eq!(w.feature.shelf.scroll_offset(), 0.);
    }
}

#[test]
fn group_and_layout_offsets_are_independent_and_search_resets_them() {
    let mut w = with_books();
    w.feature.read_activity.apply_snapshot(Default::default());
    let group = w
        .feature
        .local_store
        .as_ref()
        .unwrap()
        .create_book_group("Second")
        .unwrap();
    let filter = ShelfFilter::Group(group.id.clone());
    let books = w.feature.shelf_list();
    for book in &books.books[1..] {
        w.feature
            .shelf
            .book_groups
            .insert(book.id.clone(), group.id.clone());
    }
    w.feature.shelf.groups.push(group);
    let out = scroll_books(&mut w, 160.);
    let group_pos = text_center(&out, "Second");
    w.click(group_pos, PointerButton::Primary);
    assert_eq!(w.feature.shelf.active_filter, filter);
    assert_eq!(w.feature.shelf.scroll_offset(), 0.);
    scroll_books(&mut w, 95.);
    w.feature.nav_back();
    w.frame(vec![]);
    assert!((w.feature.shelf.scroll_offset() - 160.).abs() < 1.);
    w.feature.shelf.selected_book_id = Some(books.books[0].id.clone());
    w.feature.nav_forward();
    for _ in 0..6 {
        w.frame(vec![]);
        assert!((w.feature.shelf.scroll_offset() - 95.).abs() < 1.);
    }
    let layout = shelf_header_layout(&w);
    w.click(
        layout.views.right_center() - vec2(16., 0.),
        PointerButton::Primary,
    );
    assert!(w.feature.shelf.list_view);
    assert_eq!(w.feature.shelf.scroll_offset(), 0.);
    scroll_books(&mut w, 70.);
    w.click(
        layout.views.left_center() + vec2(16., 0.),
        PointerButton::Primary,
    );
    assert!((w.feature.shelf.scroll_offset() - 95.).abs() < 1.);
    w.click(
        layout.views.right_center() - vec2(16., 0.),
        PointerButton::Primary,
    );
    assert!((w.feature.shelf.scroll_offset() - 70.).abs() < 1.);
    w.feature.shelf.groups.clear();
    w.feature.validate_group_filter();
    assert!(!w.feature.shelf.scroll_offsets.contains_key(&filter));
    w.frame(vec![]);
    w.click(
        layout.views.left_center() + vec2(16., 0.),
        PointerButton::Primary,
    );
    assert!((w.feature.shelf.scroll_offset() - 160.).abs() < 1.);
    w.click(layout.search.center(), PointerButton::Primary);
    w.frame(vec![Event::Text("sample".into())]);
    assert_eq!(w.feature.shelf.query, "sample");
    assert!(w.feature.shelf.scroll_offsets.is_empty());
}

#[test]
fn sidebar_filters_update_the_title_without_tabs_and_restore_the_view_position() {
    for list in [false, true] {
        let mut w = with_books();
        w.feature.shelf.list_view = list;
        let book = w.feature.shelf_list().books[0].id.clone();
        w.feature.shelf.to_read_book_ids.insert(book.clone());
        let out = scroll_books(&mut w, 145.);
        assert!(!out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Text(t) if t.pos.x > SIDEBAR_WIDTH
                && matches!(t.galley.text(), "All" | "To Read" | "Finished"))
        }));
        let all = text_center(&out, "Library");
        let to_read = text_center(&out, "To Read");
        let finished = text_center(&out, "Finished");
        let out = w.click(to_read, PointerButton::Primary);
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Text(t) if t.pos.x > SIDEBAR_WIDTH && t.galley.text() == "To Read")
        }));
        assert_eq!(w.feature.shelf.active_filter, ShelfFilter::ToRead);
        let filtered = w.feature.shelf_list();
        assert_eq!(filtered.books.len(), 1);
        assert_eq!(filtered.books[0].id, book);
        let out = w.click(finished, PointerButton::Primary);
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Text(t) if t.pos.x > SIDEBAR_WIDTH && t.galley.text() == "Finished")
        }));
        assert_eq!(w.feature.shelf.active_filter, ShelfFilter::Finished);
        assert!(w.feature.shelf_list().books.is_empty());
        w.feature.nav_back();
        assert_eq!(w.feature.shelf.active_filter, ShelfFilter::ToRead);
        w.click(all, PointerButton::Primary);
        assert_eq!(w.feature.shelf.active_filter, ShelfFilter::All);
        assert!((w.feature.shelf.scroll_offset() - 145.).abs() < 1.);
        assert_eq!(w.feature.shelf.list_view, list);
    }
}

#[test]
fn folder_import_preselects_status_and_can_switch_or_clear_it_without_custom_groups() {
    for (filter, current, other) in [
        (ShelfFilter::ToRead, "To Read", "Finished"),
        (ShelfFilter::Finished, "Finished", "To Read"),
        (ShelfFilter::All, "No group", "To Read"),
    ] {
        let mut w = Window::new();
        w.feature.shelf.groups.clear();
        w.feature.shelf.enter_filter(filter);
        let out = w.frame(vec![]);
        let menu = w.click(text_center(&out, "Import"), PointerButton::Primary);
        w.click(text_center(&menu, "Import from folder"), PointerButton::Primary);
        let dialog = w.frame(vec![]);
        let label = text_center(&dialog, "Import into group");
        let choice = |out: &FullOutput, name: &str| out.shapes.iter().rev().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.job.text == name && t.pos.x > label.x =>
                Some(t.pos + t.galley.size() / 2.),
            _ => None,
        }).unwrap_or_else(|| panic!("Missing import option {name}"));
        let selected = choice(&dialog, current);
        assert!((selected.y - label.y).abs() < 6.);
        let menu = w.click(selected, PointerButton::Primary);
        let dialog = w.click(choice(&menu, other), PointerButton::Primary);
        let menu = w.click(choice(&dialog, other), PointerButton::Primary);
        let dialog = w.click(choice(&menu, "No group"), PointerButton::Primary);
        assert!((choice(&dialog, "No group").y - label.y).abs() < 6.);
    }
}

#[test]
fn folder_import_group_selector_uses_current_group_and_selects_created_group() {
    let mut w = Window::new();
    let store = SyncStore::open_at(w.dir.path().join("groups.sqlite3"), "test").unwrap();
    let first = store.create_book_group("Science").unwrap();
    let second = store.create_book_group("Literature").unwrap();
    w.feature.shelf.groups = vec![first.clone(), second];
    w.feature.local_store = Some(store);
    w.feature.shelf.enter_filter(ShelfFilter::Group(first.id));
    let out = w.frame(vec![]);
    let menu = w.click(text_center(&out, "Import"), PointerButton::Primary);
    w.click(text_center(&menu, "Import from folder"), PointerButton::Primary);
    let dialog = w.frame(vec![]);
    let label = text_center(&dialog, "Import into group");
    let value = |out: &FullOutput| out.shapes.iter().find_map(|shape| match &shape.shape {
        Shape::Text(t) if (t.pos.y + t.galley.size().y / 2. - label.y).abs() < 6.
                && t.pos.x > label.x + 40. => Some((t.galley.job.text.clone(), t.pos + t.galley.size() / 2.)),
        _ => None,
    }).expect("group selector is in the label row");
    let (current, selector) = value(&dialog);
    assert_eq!(current, "Science");
    let menu = w.click(selector, PointerButton::Primary);
    text_center(&menu, "No group");
    let item = menu.shapes.iter().find_map(|shape| match &shape.shape {
        Shape::Text(t) if t.galley.job.text == "Literature" && t.pos.x > label.x =>
            Some(t.pos + t.galley.size() / 2.),
        _ => None,
    }).unwrap();
    let dialog = w.click(item, PointerButton::Primary);
    let (current, selector) = value(&dialog);
    assert_eq!(current, "Literature");
    let menu = w.click(selector, PointerButton::Primary);
    w.click(text_center(&menu, "New group"), PointerButton::Primary);
    let edited = w.frame(vec![Event::Text("New destination".into())]);
    w.click(text_center(&edited, "Save"), PointerButton::Primary);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    w.feature.spawn_import(&runtime, move |message| send.send(message).unwrap());
    w.feature.complete_import(receive.recv_timeout(Duration::from_secs(5)).unwrap());
    let dialog = w.frame(vec![]);
    assert_eq!(value(&dialog).0, "New destination");
    assert!(w.feature.shelf.groups.iter().any(|g| g.name == "New destination"));
    w.escape();
    assert!(!w.feature.imports.visible());
}
