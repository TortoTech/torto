//! Shelf selection handles and floating batch actions.
use super::*;
use crate::ui::{interface_size, visually_centered_text_y};
use egui::{FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

pub(super) const BADGE_INSET: f32 = 18.;
pub(super) const BADGE_RADIUS: f32 = 10.;
pub(super) const BADGE_HIT_RADIUS: f32 = 14.;

const BOTTOM: f32 = 24.0;
const GAP: f32 = 10.0;

fn button_height() -> f32 {
    (interface_size(14.) + 14.).max(30.)
}

pub(super) fn bottom_space() -> f32 {
    BOTTOM + button_height() + 32.
}

fn badge_center(cover: Rect) -> Pos2 {
    cover.right_bottom() - Vec2::splat(BADGE_INSET)
}

pub(super) fn badge_hit(cover: Rect, pos: Pos2) -> bool {
    badge_center(cover).distance(pos) <= BADGE_HIT_RADIUS
}

pub(super) fn paint_badge(painter: &egui::Painter, cover: Rect, selected: bool) {
    let center = badge_center(cover);
    // Spread the shadow beyond the badge so egui can feather it across the full blur width.
    let shadow = egui::Shadow {
        offset: [0, 3],
        blur: 26,
        spread: 4,
        color: Color32::from_black_alpha(11),
    };
    painter.add(shadow.as_shape(Rect::from_center_size(center, Vec2::splat(2. * BADGE_RADIUS)), 10));
    if selected {
        let outline = if palette().dark {
            Color32::WHITE
        } else {
            Color32::BLACK
        };
        painter.rect_stroke(
            cover.expand(4.),
            COVER_RADIUS + 4,
            Stroke::new(2., outline),
            StrokeKind::Inside,
        );
        painter.circle_filled(center, BADGE_RADIUS, Color32::BLACK);
        painter.line(
            vec![
                center + vec2(-4., 0.),
                center + vec2(-1., 3.),
                center + vec2(4., -4.),
            ],
            Stroke::new(2., Color32::WHITE),
        );
    } else {
        painter.circle(
            center,
            BADGE_RADIUS,
            Color32::WHITE,
            Stroke::new(1., Color32::from_black_alpha(10)),
        );
    }
}

impl ShelfState {
    pub(super) fn has_selection(&self) -> bool {
        !self.selected_book_ids.is_empty()
    }

    pub(super) fn toggle_selection(&mut self, id: &str) {
        self.selected_book_id = Some(id.to_owned());
        if !self.selected_book_ids.remove(id) {
            self.selected_book_ids.insert(id.to_owned());
        }
    }

    pub(super) fn exit_selection(&mut self) {
        self.selected_book_ids.clear();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    All,
    Group,
    Remove,
    More,
    Close,
}

impl Action {
    fn button(
        self,
        ui: &Ui,
        rect: Rect,
        label: &str,
        text: Option<&Arc<egui::Galley>>,
    ) -> Response {
        let response = ui
            .interact(rect, ui.scope_id().with(self as u8), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
        let p = ui.painter();
        let (fill, ink, icon) = match self {
            Self::All => (Color32::WHITE, Color32::BLACK, Some(Icon::CheckCircle)),
            Self::Group => (
                Color32::from_white_alpha(12),
                Color32::WHITE,
                Some(Icon::FolderMove),
            ),
            Self::Remove => (palette().error, Color32::WHITE, Some(Icon::Trash2)),
            Self::More => (Color32::TRANSPARENT, Color32::WHITE, None),
            Self::Close => (Color32::TRANSPARENT, Color32::WHITE, Some(Icon::X)),
        };
        let hovered = response.hovered()
            || response.has_focus()
            || egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        let fill = if hovered {
            fill.blend(ink.gamma_multiply(if response.is_pointer_button_down_on() {
                0.22
            } else {
                0.12
            }))
        } else {
            fill
        };
        let border = if self == Self::Group {
            Stroke::new(1., Color32::from_white_alpha(40))
        } else {
            Stroke::NONE
        };
        p.rect(rect, rect.height() / 2., fill, border, StrokeKind::Inside);
        let center = rect.center() - vec2(text.map_or(0., |t| (t.size().x + 5.) / 2.), 0.);
        if let Some(icon) = icon {
            paint_icon(
                ui,
                Rect::from_center_size(center, Vec2::splat(16.)),
                icon,
                ink,
            );
        } else {
            for dx in [-5., 0., 5.] {
                p.circle_filled(center + vec2(dx, 0.), 1.5, ink);
            }
        }
        if let Some(text) = text {
            p.galley_with_override_text_color(
                pos2(center.x + 13., visually_centered_text_y(center.y, text)),
                text.clone(),
                ink,
            );
            response
        } else if hovered && !egui::Popup::is_any_open(ui.ctx()) {
            response.action_tip(label)
        } else {
            response
        }
    }
}

impl ShelfFeature {
    pub(super) fn shelf_batch_bar(
        &mut self,
        ui: &mut Ui,
        viewport: Rect,
        books: &[LibraryBook],
        blocked: bool,
    ) {
        let lang = self.language;
        let count = self.shelf.selected_book_ids.len();
        // shelf_content has already removed IDs outside the current filter.
        let all = count == books.len();
        let count_label = if lang.resolved() == AppLanguage::English {
            format!("{count} selected")
        } else {
            format!("已选择 {count} 本")
        };
        let captions = [
            if all {
                lang.text("取消全选", "Deselect all")
            } else {
                lang.text("全选", "Select all")
            },
            lang.text("分组至", "Move to group"),
            lang.text("移出书架", "Remove from shelf"),
            lang.text("更多", "More"),
            lang.text("退出多选", "Exit selection"),
        ];
        let layout = |s: &str| {
            ui.painter().layout_no_wrap(
                s.into(),
                FontId::proportional(interface_size(13.)),
                Color32::WHITE,
            )
        };
        let count_text = layout(&count_label);
        let labels = captions[..3].iter().map(|s| layout(s)).collect::<Vec<_>>();
        let height = button_height();
        let mut widths = [height; 5];
        let available = viewport.width() - SHELF_SCROLLBAR_GUTTER;
        let mut caption_count = 3;
        for (w, t) in widths.iter_mut().zip(&labels) {
            *w = t.size().x + 41.;
        }
        let width =
            |w: &[f32]| w.iter().sum::<f32>() + GAP * 4. + 24. + 40. + 14. + count_text.size().x;
        while width(&widths) > available && caption_count > 0 {
            caption_count -= 1;
            widths[caption_count] = height;
        }
        let size = vec2(width(&widths).min(available), height + 16.);
        let center = pos2(
            viewport.center().x - SHELF_SCROLLBAR_GUTTER / 2.,
            viewport.bottom() - BOTTOM - size.y / 2.,
        );
        let bar = Rect::from_center_size(center, size);
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("batch-bar").max_rect(bar));
        if blocked {
            let opacity = child.opacity();
            child.disable();
            child.set_opacity(opacity);
        }
        let ui = &mut child;
        // Claim the gaps between actions too, so a click cannot reach the book beneath.
        ui.interact(bar, ui.scope_id().with("surface"), Sense::click());
        let shadow = egui::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(36),
        };
        let radius = size.y / 2.;
        ui.painter().add(shadow.as_shape(bar, radius));
        ui.painter().rect_filled(
            bar,
            radius,
            Color32::from_rgba_unmultiplied(47, 48, 50, 240),
        );
        let mut x = bar.right() - 14. - widths.iter().sum::<f32>() - GAP * 4.;
        let start = bar.left() + 24.;
        let count_rect = Rect::from_min_max(pos2(start, bar.top()), pos2(x - 8., bar.bottom()));
        if count_text.size().x <= count_rect.width() {
            ui.painter().galley(
                pos2(start, visually_centered_text_y(center.y, &count_text)),
                count_text,
                Color32::WHITE,
            );
        } else {
            ui.painter().with_clip_rect(count_rect).text(
                count_rect.center(),
                egui::Align2::CENTER_CENTER,
                count.to_string(),
                FontId::proportional(13.),
                Color32::WHITE,
            );
        }
        let actions = [
            Action::All,
            Action::Group,
            Action::Remove,
            Action::More,
            Action::Close,
        ];
        for (i, action) in actions.into_iter().enumerate() {
            let rect = Rect::from_min_size(pos2(x, bar.top() + 8.), vec2(widths[i], height));
            x += widths[i] + GAP;
            let response = action.button(ui, rect, captions[i], labels[..caption_count].get(i));
            if blocked {
                continue;
            }
            match action {
                Action::All if response.clicked() => {
                    if all {
                        self.shelf.exit_selection();
                    } else {
                        self.shelf
                            .selected_book_ids
                            .extend(books.iter().map(|b| b.id.clone()));
                    }
                }
                Action::Remove if response.clicked() => {
                    self.shelf.batch_remove_confirmation =
                        Some(self.shelf.selected_book_ids.iter().cloned().collect())
                }
                Action::Close if response.clicked() => self.shelf.exit_selection(),
                Action::Group | Action::More => {
                    egui::Popup::menu(&response)
                        .align(egui::emath::RectAlign::TOP)
                        .frame(crate::ui::popup_frame(ui.style(), 1.))
                        .show(|ui| self.batch_menu(ui, action));
                }
                _ => {}
            }
        }
        if count != self.shelf.selected_book_ids.len() {
            ui.ctx().request_repaint();
        }
    }

    fn batch_menu(&mut self, ui: &mut Ui, action: Action) {
        let lang = self.language;
        let selection = &self.shelf.selected_book_ids;
        let ids = || selection.iter().cloned().collect::<Vec<_>>();
        let edit = if action == Action::Group {
            prepare_shelf_menu(ui, interface_size(168.).max(168.));
            if self.shelf.groups.is_empty() {
                ui.add_enabled_ui(false, |ui| {
                    navigation_row(
                        ui,
                        None,
                        lang.text("暂无分组", "No groups"),
                        false,
                        None,
                        palette().muted,
                    )
                });
            }
            egui::ScrollArea::vertical()
                .max_height(280.)
                .show(ui, |ui| {
                    self.shelf.groups.iter().find_map(|group| {
                        navigation_row(ui, None, &group.name, false, None, palette().text)
                            .clicked()
                            .then(|| ShelfEdit::Group(ids(), Some(group.id.clone())))
                    })
                })
                .inner
        } else {
            prepare_book_menu(ui, lang);
            let to_read = self.shelf.active_filter == ShelfFilter::ToRead
                || selection
                    .iter()
                    .all(|id| self.shelf.to_read_book_ids.contains(id));
            let finished = self.shelf.active_filter == ShelfFilter::Finished
                || selection
                    .iter()
                    .all(|id| self.statistics.status(id) == crate::statistics::Status::Finished);
            let (icon, label) = if to_read {
                (Icon::X, lang.text("从待读移除", "Remove from To Read"))
            } else {
                (
                    Icon::CircleArrowRight,
                    lang.text("添加到待读", "Add to To Read"),
                )
            };
            let (status_icon, status_label) = if finished {
                (
                    Icon::BookOpen,
                    lang.text("标记为仍在阅读", "Mark as reading"),
                )
            } else {
                (
                    Icon::CheckCircle,
                    lang.text("标记为读完", "Mark as finished"),
                )
            };
            if navigation_button(ui, icon, label, false).clicked() {
                Some(ShelfEdit::ToRead(ids(), !to_read))
            } else if navigation_button(ui, status_icon, status_label, false).clicked() {
                Some(ShelfEdit::Finished(ids(), !finished))
            } else if matches!(self.shelf.active_filter, ShelfFilter::Group(_))
                && navigation_button(
                    ui,
                    Icon::X,
                    lang.text("从分组移除", "Remove from group"),
                    false,
                )
                .clicked()
            {
                Some(ShelfEdit::Group(ids(), None))
            } else {
                None
            }
        };
        if let Some(edit) = edit {
            self.shelf_edits.push_back(edit);
            self.shelf.exit_selection();
            ui.close();
        }
    }
}
