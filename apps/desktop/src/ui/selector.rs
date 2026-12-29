//! Common selection buttons and menus for the reader and Settings.
use super::{self as ui, ActionTipExt, Icon, palette, popup_frame};
use egui::{Response, Ui, Vec2};
use std::sync::Arc;

fn selector_text(ui: &Ui, name: &str, max_width: f32) -> Arc<egui::Galley> {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(name.into(), font, palette().text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(1.));
    ui.painter().layout_job(job)
}

pub(crate) fn button(
    ui: &mut Ui,
    label: &str,
    selected: &str,
    width: Option<f32>,
) -> egui::Response {
    let p = palette();
    let limit = width.unwrap_or_else(|| ui.available_width());
    let text = selector_text(ui, selected, limit - 40.);
    let truncated = text.elided;
    let size = Vec2::new(
        width.unwrap_or(text.size().x + 40.),
        (text.size().y + 8.).max(28.),
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::ComboBox, ui.is_enabled(), label);
        info.current_text_value = Some(selected.into());
        info
    });
    let overlay = ui::action_fill(&response, false);
    let fill = if overlay == egui::Color32::TRANSPARENT
        && egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response))
    {
        p.surface_muted
    } else {
        p.surface.blend(overlay)
    };
    ui.painter().rect(
        rect,
        10.,
        fill,
        egui::Stroke::new(1., p.border),
        egui::StrokeKind::Inside,
    );
    let y = ui::visually_centered_text_y(rect.center().y, &text);
    ui.painter()
        .galley(egui::pos2(rect.left() + 12., y), text, p.text);
    ui::paint_icon(
        ui,
        egui::Rect::from_center_size(rect.right_center() - Vec2::new(17., 0.), Vec2::splat(16.)),
        Icon::ChevronDown,
        p.muted,
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if truncated && !egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response))
    {
        response.action_tip(selected)
    } else {
        response
    }
}

pub(crate) fn option_height(ui: &Ui) -> f32 {
    (ui.text_style_height(&egui::TextStyle::Button) + 14.).max(40.)
}

pub(crate) fn option(ui: &mut Ui, name: &str, selected: bool) -> Response {
    let response = option_row(ui, name, selected, egui::Role::MenuItemRadio);
    if response.clicked() {
        ui.close();
    }
    response
}

pub(crate) fn multi_option(ui: &mut Ui, name: &str, selected: bool) -> Response {
    option_row(ui, name, selected, egui::Role::MenuItemCheckBox)
}

fn option_row(ui: &mut Ui, name: &str, selected: bool, role: egui::Role) -> Response {
    let p = palette();
    let width = ui.available_width();
    let height = option_height(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(role, ui.is_enabled(), selected, name));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let title = selector_text(ui, name, width - 38.);
    let truncated = title.elided;
    ui.painter()
        .rect_filled(rect, 10., ui::action_fill(&response, false));
    let y = ui::visually_centered_text_y(rect.center().y, &title);
    ui.painter()
        .galley(egui::pos2(rect.left() + 9., y), title, p.text);
    if selected {
        ui::paint_icon(
            ui,
            egui::Rect::from_center_size(
                rect.right_center() - Vec2::new(17., 0.),
                Vec2::splat(17.),
            ),
            Icon::Check,
            p.text,
        );
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if truncated {
        response.action_tip(name)
    } else {
        response
    }
}

pub(crate) fn value<T: PartialEq>(ui: &mut Ui, current: &mut T, value: T, text: &str) {
    if option(ui, text, *current == value).clicked() && *current != value {
        *current = value;
    }
}

pub(crate) fn menu(button: &Response, width: f32, content: impl FnOnce(&mut Ui)) {
    let ctx = &button.ctx;
    let frame = popup_frame(&ctx.global_style(), 1.).corner_radius(16);
    let popup = egui::Popup::menu(button)
        .align(egui::emath::RectAlign::BOTTOM_END)
        .align_alternatives(&[egui::emath::RectAlign::TOP_END])
        .width(width)
        .gap(5.)
        // Text input, scrolling and multi-select must keep the menu open.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .frame(frame);
    let popup_id = popup.get_id();
    popup.show(|ui| {
        ui.set_width((width - frame.total_margin().sum().x).max(1.));
        ui.spacing_mut().item_spacing.y = 0.;
        content(ui);
    });
    let expanded = egui::Popup::is_id_open(ctx, popup_id);
    ctx.accesskit_node_builder(button.id, |node| {
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
        node.set_expanded(expanded);
    });
}
