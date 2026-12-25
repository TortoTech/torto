//! Single-record deletion from the sidebar and thought popups.
use super::{DesktopReader, StoredHighlight};
use crate::ui::{self, Icon};
use egui::{FontId, Rect, Response, RichText, Ui, Vec2};

pub(super) struct DeleteConfirmation {
    target: StoredHighlight,
    focus_cancel: bool,
}

fn thought(row: &StoredHighlight) -> Option<&str> {
    row.note.as_deref().filter(|note| !note.trim().is_empty())
}

/// Keep the sidebar and the confirmation preview identical, including wrapping.
pub(super) fn preview(ui: &mut Ui, row: &StoredHighlight) {
    let p = ui::palette();
    let width = ui.available_width().max(40.0);
    ui.spacing_mut().item_spacing.y = 6.0;
    let note = thought(row);
    let (size, color, wrap_width) = if let Some(text) = note {
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .size(ui::scaled_font_size(12.0))
                    .color(p.text),
            )
            .wrap(),
        );
        (11.0, p.muted, width - 10.0)
    } else {
        (12.0, p.text, width)
    };
    let mut job = egui::text::LayoutJob::simple(
        row.quote.split_whitespace().collect::<Vec<_>>().join(" "),
        FontId::proportional(ui::scaled_font_size(size)),
        color,
        wrap_width,
    );
    job.wrap.max_rows = 3;
    job.wrap.overflow_character = Some('…');
    if note.is_some() {
        let quote = ui.painter().layout_job(job);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let size = Vec2::new(2.0, quote.size().y.max(16.0));
            let (bar, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            ui.painter().rect_filled(bar, 1.0, p.border);
            ui.label(quote);
        });
    } else {
        ui.label(job);
    }
}

fn delete_requested(
    ui: &mut Ui,
    mut card: Response,
    label: &str,
    menu: &mut Option<egui::Id>,
) -> bool {
    let mut delete = false;
    if let Some(badge) = ui::corner_remove_button(ui, card.rect, card.id.with("remove"), label) {
        delete = badge.clicked();
        card |= badge;
    }
    let popup = egui::Popup::context_menu(&card);
    if card.secondary_clicked() {
        *menu = Some(popup.get_id());
    }
    popup.frame(ui::popup_frame(ui.style(), 1.0)).show(|ui| {
        ui.set_width(ui::interface_size(128.0).max(128.0));
        if ui::navigation_row(
            ui,
            Some(Icon::Trash2),
            label,
            false,
            None,
            ui::palette().error_text,
        )
        .clicked()
        {
            delete = true;
            ui.close();
        }
    });
    delete
}

impl DesktopReader {
    pub(super) fn highlight_card_action(&mut self, ui: &mut Ui, rect: Rect, row: &StoredHighlight) {
        let card = ui
            .interact(
                rect,
                ui.scope_id().with(("highlight-card", &row.id)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let navigate = card.clicked();
        if !self.annotation_edits.is_pending()
            && self.annotation_edits.deletion.is_none()
            && delete_requested(
                ui,
                card,
                self.language.text("删除", "Delete"),
                &mut self.annotation_edits.delete_menu,
            )
        {
            self.request_highlight_deletion(&row.id);
        } else if navigate {
            self.go_to_highlight(&row.id);
            if thought(row).is_some() {
                self.open_sidebar_thoughts(&row.id);
            } else {
                self.close_thought_popup();
            }
        }
    }

    pub(super) fn request_highlight_deletion(&mut self, id: &str) {
        if !self.annotation_edits.is_pending()
            && self.annotation_edits.deletion.is_none()
            && let Some(row) = self.highlights.iter().find(|row| row.id == id)
        {
            self.annotation_edits.deletion = Some(DeleteConfirmation {
                target: row.clone(),
                focus_cancel: true,
            });
        }
    }

    pub(super) fn highlight_delete_dialog(&mut self, ctx: &egui::Context) {
        let pending = self.annotation_edits.is_pending();
        let Some(dialog) = &mut self.annotation_edits.deletion else {
            return;
        };
        let row = &dialog.target;
        // A sync refresh may have removed or edited the entry while the dialog was open.
        if row.book_id != self.book_id || !self.highlights.contains(row) || pending {
            self.annotation_edits.deletion = None;
            return;
        }
        let language = self.language;
        let question = if thought(row).is_some() {
            language.text("确定要删除这条想法吗？", "Delete this thought?")
        } else {
            language.text("确定要删除这条高亮吗？", "Delete this highlight?")
        };
        let bounds = ui::overlay_rect(ctx);
        let mut confirm = false;
        let response = ui::modal(ctx, egui::Id::unique("reader-delete-highlight"), 0.24)
            .frame(ui::popup_frame(&ctx.global_style(), 1.0).inner_margin(20))
            .show(ctx, |ui| {
                ui.set_width((bounds.width() - 68.0).clamp(160.0, 344.0));
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 14.0);
                ui.label(question);
                egui::ScrollArea::vertical()
                    .id_salt(("delete-preview", &row.id))
                    .auto_shrink([false, true])
                    .max_height((bounds.height() - 180.0).clamp(54.0, 240.0))
                    .show(ui, |ui| preview(ui, row));
                ui::dialog_actions(ui, |ui| {
                    confirm =
                        ui::dialog_danger_button(ui, language.text("删除", "Delete")).clicked();
                    let cancel =
                        ui::dialog_action_button(ui, language.text("取消", "Cancel"), false);
                    if std::mem::take(&mut dialog.focus_cancel) {
                        cancel.request_focus();
                    }
                    if cancel.clicked() {
                        ui.close();
                    }
                });
            });
        if response.should_close() {
            self.annotation_edits.deletion = None;
        } else if confirm {
            let id = row.id.clone();
            self.annotation_edits.deletion = None;
            self.remove_confirmed_highlight(id);
        }
    }
}
