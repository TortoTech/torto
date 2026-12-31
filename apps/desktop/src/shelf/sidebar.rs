//! A single library sidebar, shared by shelf filters and statistics.
use super::chrome::{label, row_height, strong_font, title_center_y};
use super::*;
use crate::ui::{ActionTip, interface_size};
use egui::{FontId, Rect, Response, Sense, Ui, UiBuilder, pos2, vec2};

fn normal() -> Color32 {
    if palette().dark {
        Color32::from_gray(215)
    } else {
        Color32::from_rgb(66, 70, 76)
    }
}
fn secondary() -> Color32 {
    if palette().dark {
        palette().muted
    } else {
        Color32::from_rgb(135, 138, 142)
    }
}

fn row(
    ui: &Ui,
    rect: Rect,
    glyph: Icon,
    text: &str,
    count: Option<usize>,
    selected: bool,
    action: Option<&Response>,
) -> Response {
    // The import button is a sibling of the row, never a nested click target.
    let mut hit = rect;
    if let Some(button) = action {
        hit.max.x = button.rect.left();
    }
    let response = ui
        .interact(hit, ui.scope_id().with(glyph.name()), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = ui.is_enabled() && ui.rect_contains_pointer(rect);
    let expanded = action
        .is_some_and(|r| egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(r)));
    let reveal = action.is_some_and(|r| {
        hovered
            || expanded
            || response.has_focus()
            || r.has_focus()
            || r.is_pointer_button_down_on()
    });
    let p = palette();
    let fill = if selected {
        if p.dark {
            p.active_fill
        } else {
            Color32::from_rgb(234, 237, 240)
        }
    } else if hovered || expanded || response.has_focus() {
        if p.dark {
            p.hovered_fill
        } else {
            Color32::from_rgb(239, 240, 242)
        }
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 10.0, fill);
    let ink = if selected && !p.dark {
        Color32::from_rgb(27, 29, 32)
    } else if selected {
        p.text
    } else {
        normal()
    };
    paint_icon(
        ui,
        Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(16.0)),
        glyph,
        ink,
    );
    let mut title = rect;
    title.min.x += 32.0;
    title.max.x -= 8.0;
    if let Some(button) = action.filter(|_| reveal) {
        title.max.x = button.rect.left() - 4.0;
        // Keep the selected row's background uninterrupted on hover.
        let active = button.hovered()
            || button.has_focus()
            || button.is_pointer_button_down_on()
            || expanded;
        paint_icon(
            ui,
            Rect::from_center_size(button.rect.center(), Vec2::splat(16.0)),
            Icon::Plus,
            if active { p.text } else { secondary() },
        );
    } else if let Some(count) = count {
        let galley = ui.painter().layout_no_wrap(
            count.to_string(),
            FontId::proportional(interface_size(12.0)),
            if selected { ink } else { secondary() },
        );
        let width = galley.size().x.max(16.0);
        let x = title.right() - (width + galley.size().x) * 0.5;
        let y = crate::ui::visually_centered_text_y(rect.center().y, &galley);
        ui.painter().galley(pos2(x, y), galley, secondary());
        title.max.x -= width + 8.0;
    }
    let clipped = label(
        ui,
        title,
        text,
        FontId::proportional(interface_size(14.0)),
        ink,
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, text)
    });
    if clipped {
        response.on_hover_text(text)
    } else {
        response
    }
}

fn round_button(
    ui: &Ui,
    center: egui::Pos2,
    size: f32,
    glyph: Icon,
    tip: ActionTip<'_>,
) -> Response {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let response = ui
        .interact(rect, ui.scope_id().with(glyph.name()), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter()
        .circle_filled(center, size / 2.0, crate::ui::action_fill(&response, false));
    let ink = if response.hovered() || response.is_pointer_button_down_on() {
        palette().text
    } else if glyph == Icon::Plus {
        secondary()
    } else if palette().dark {
        palette().muted
    } else {
        Color32::from_rgb(159, 162, 166)
    };
    let icon_size = if glyph == Icon::Plus { 16.0 } else { 24.0 };
    paint_icon(
        ui,
        Rect::from_center_size(center, Vec2::splat(icon_size)),
        glyph,
        ink,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), glyph.name())
    });
    response.action_tip(tip)
}

impl ShelfFeature {
    fn sidebar_counts(&mut self) -> Arc<ShelfCounts> {
        Arc::clone(self.view_cache.counts.get_or_insert_with(|| {
            let mut counts = ShelfCounts::default();
            for book in self.shelf.library.books() {
                if self.statistics.status(&book.id) == crate::statistics::Status::Finished {
                    counts.finished += 1;
                }
                if self.shelf.to_read_book_ids.contains(&book.id) {
                    counts.to_read += 1;
                }
                if let Some(group) = self.shelf.book_groups.get(&book.id) {
                    *counts.groups.entry(group.clone()).or_default() += 1;
                }
            }
            Arc::new(counts)
        }))
    }

    pub(super) fn sidebar(&mut self, ui: &mut Ui, blocked: bool) {
        if blocked {
            ui.disable();
        }
        let language = self.language;
        let counts = self.sidebar_counts();
        let area = ui.max_rect().shrink2(vec2(8.0, 0.0));
        let height = row_height();
        let first_y = area.top() + title_center_y();
        let line = |y| Rect::from_center_size(pos2(area.center().x, y), vec2(area.width(), height));
        let mut brand = line(area.top() + 18.0);
        brand.min.x += 8.0;
        label(ui, brand, "Torto", strong_font(20.0), normal());

        let mut destination = None;
        let library = line(first_y);
        let quick = ui
            .interact(
                Rect::from_center_size(pos2(area.right() - 16.0, first_y), Vec2::splat(28.0)),
                ui.scope_id().with("quick-import"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let stats = self.statistics.open;
        let current = &self.shelf.active_filter;
        if row(
            ui,
            library,
            Icon::Library,
            language.text("书架", "Library"),
            Some(self.shelf.library.books().len()),
            !stats && *current == ShelfFilter::All,
            Some(&quick),
        )
        .clicked()
        {
            destination = Some(ShelfNavEntry::Shelf(ShelfFilter::All));
        }
        if !blocked {
            let quick = quick.action_tip(ActionTip::shortcut(
                language.text("导入书籍", "Import books"),
                &self.import_books_shortcut,
            ));
            self.imports
                .menu(&quick, language, &self.import_books_shortcut, None);
        }
        let statistics = line(first_y + height + 1.0);
        if row(
            ui,
            statistics,
            Icon::ReadingStats,
            language.text("统计", "Statistics"),
            None,
            stats,
            None,
        )
        .clicked()
        {
            destination = Some(ShelfNavEntry::Statistics);
        }

        let mut caption = line(statistics.center().y + height + 16.0);
        caption.min.x += 8.0;
        label(
            ui,
            caption,
            language.text("分组", "Groups"),
            FontId::proportional(interface_size(14.0)),
            secondary(),
        );
        if round_button(
            ui,
            pos2(caption.right() - 16.0, caption.center().y),
            28.0,
            Icon::Plus,
            language.text("新建分组", "New group").into(),
        )
        .clicked()
        {
            self.shelf.group_dialog = Some(GroupDialogState::Create {
                name: String::new(),
            });
        }

        let footer_y = area.bottom() - 29.0;
        let groups = Rect::from_min_max(
            pos2(area.left(), caption.bottom() + 4.0),
            pos2(area.right(), footer_y - 26.0),
        );
        let mut group_ui = ui.new_child(UiBuilder::new().id_salt("groups").max_rect(groups));
        group_ui.set_clip_rect(ui.clip_rect().intersect(groups));
        group_ui.spacing_mut().item_spacing.y = 1.0;
        egui::ScrollArea::vertical()
            .id_salt("shelf-drawer-groups")
            .auto_shrink([false, false])
            .show_rows(
                &mut group_ui,
                height,
                2 + self.shelf.groups.len(),
                |ui, range| {
                    for index in range {
                        let (rect, _) = ui.allocate_exact_size(
                            vec2(ui.available_width(), height),
                            Sense::hover(),
                        );
                        // State filters never become assignable or editable book groups.
                        let (glyph, text, count, filter) = match index {
                            0 => (
                                Icon::CircleArrowRight,
                                language.text("待读", "To Read"),
                                counts.to_read,
                                ShelfFilter::ToRead,
                            ),
                            1 => (
                                Icon::CheckCircle,
                                language.text("已读完", "Finished"),
                                counts.finished,
                                ShelfFilter::Finished,
                            ),
                            _ => {
                                let group = &self.shelf.groups[index - 2];
                                (
                                    Icon::Folder,
                                    group.name.as_str(),
                                    counts.groups.get(&group.id).copied().unwrap_or(0),
                                    ShelfFilter::Group(group.id.clone()),
                                )
                            }
                        };
                        let row_ui = ui
                            .new_child(UiBuilder::new().id_salt(filter.to_stored()).max_rect(rect));
                        let response = row(
                            &row_ui,
                            rect,
                            glyph,
                            text,
                            Some(count),
                            !stats && *current == filter,
                            None,
                        );
                        if let ShelfFilter::Group(id) = &filter
                            && !blocked
                        {
                            let rename = || GroupDialogState::Rename {
                                id: id.clone(),
                                name: text.to_owned(),
                            };
                            if response.double_clicked() {
                                self.shelf.group_dialog = Some(rename());
                            }
                            egui::Popup::context_menu(&response)
                                .frame(crate::ui::popup_frame(ui.style(), 1.0))
                                .show(|ui| {
                                    prepare_shelf_menu(ui, interface_size(128.0).max(128.0));
                                    if navigation_button(
                                        ui,
                                        Icon::Pencil,
                                        language.text("重命名", "Rename"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        self.shelf.group_dialog = Some(rename());
                                        ui.close();
                                    }
                                    shelf_context_menu_separator(ui);
                                    if navigation_row(
                                        ui,
                                        Some(Icon::Trash2),
                                        language.text("删除", "Delete"),
                                        false,
                                        None,
                                        palette().error_text,
                                    )
                                    .clicked()
                                    {
                                        self.shelf.group_dialog = Some(GroupDialogState::Delete {
                                            id: id.clone(),
                                            name: text.to_owned(),
                                        });
                                        ui.close();
                                    }
                                });
                        }
                        if response.clicked() {
                            destination = Some(ShelfNavEntry::Shelf(filter));
                        }
                    }
                },
            );
        if let Some(destination) = destination {
            self.navigate(destination);
        }

        let center = |x| pos2(area.left() + x, footer_y);
        paint_icon(
            ui,
            Rect::from_center_size(center(16.0), Vec2::splat(18.0)),
            Icon::Torto,
            secondary(),
        );
        let version = Rect::from_min_max(
            center(32.0) - vec2(0.0, 18.0),
            center(area.width() - 80.0) + vec2(0.0, 18.0),
        );
        if label(
            ui,
            version,
            env!("CARGO_PKG_VERSION"),
            FontId::proportional(interface_size(13.0)),
            secondary(),
        ) {
            ui.interact(version, ui.scope_id().with("version"), Sense::hover())
                .on_hover_text(env!("CARGO_PKG_VERSION"));
        }
        if round_button(
            ui,
            center(area.width() - 58.0),
            36.0,
            Icon::Mail,
            ActionTip::shortcut(
                language.text("反馈问题", "Report an issue"),
                &self.open_feedback_shortcut,
            ),
        )
        .clicked()
        {
            self.feedback_requested = Some(String::new());
        }
        if round_button(
            ui,
            center(area.width() - 18.0),
            36.0,
            Icon::Settings,
            ActionTip::shortcut(
                language.text("设置", "Settings"),
                &self.open_settings_shortcut,
            ),
        )
        .clicked()
        {
            self.settings_requested = true;
        }
    }
}
