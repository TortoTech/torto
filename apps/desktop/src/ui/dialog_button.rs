//! Dialog actions share a shape and metrics. Choice controls keep their own
//! selected state and do not use a dialog's primary/secondary hierarchy.
use super::{LoadingSpinner, Palette, action_fill, palette, visually_centered_text_y};
use egui::{Color32, FontId, Rect, Response, Role, Sense, Stroke, TextStyle, Ui, Vec2, WidgetInfo};

const MIN_SIZE: Vec2 = Vec2::new(68.0, 32.0);

/// Lay out the primary action first on the right, without inheriting the previous dialog's height.
pub(crate) fn dialog_actions(ui: &mut Ui, actions: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), MIN_SIZE.y),
        egui::Layout::right_to_left(egui::Align::Center),
        actions,
    );
}

#[derive(Clone, Copy)]
enum Action {
    Primary,
    Secondary,
    Danger,
}

struct Colors {
    fill: Color32,
    text: Color32,
    border: Stroke,
}

impl Action {
    fn colors(self, p: Palette) -> Colors {
        let ink = Color32::from_gray(23);
        match self {
            Self::Primary => Colors {
                fill: Color32::from_gray(if p.dark { 245 } else { 31 }),
                text: if p.dark { ink } else { Color32::WHITE },
                border: Stroke::NONE,
            },
            Self::Secondary => Colors {
                fill: Color32::TRANSPARENT,
                text: p.text,
                border: Stroke::new(1.0, Color32::from_gray(if p.dark { 86 } else { 217 })),
            },
            Self::Danger => Colors {
                fill: p.error,
                text: if p.dark { ink } else { Color32::WHITE },
                border: Stroke::NONE,
            },
        }
    }

    fn overlay(self, p: Palette, response: &Response) -> Color32 {
        // A filled action inverts the surface. Its overlay must also invert
        // so a white button in dark mode still changes on hover.
        if matches!(self, Self::Secondary) {
            action_fill(response, false)
        } else if response.enabled() {
            let alpha = if response.is_pointer_button_down_on() {
                44
            } else if response.hovered() || response.has_focus() {
                22
            } else {
                0
            };
            if p.dark {
                Color32::from_black_alpha(alpha)
            } else {
                Color32::from_white_alpha(alpha)
            }
        } else {
            Color32::TRANSPARENT
        }
    }
}

/// Compact controls for settings cards and the reader's settings panel.
pub(crate) fn settings_action_button(
    ui: &mut Ui,
    label: &str,
    primary: bool,
    size: Option<Vec2>,
) -> Response {
    let p = palette();
    let (action, colors) = if primary {
        (Action::Primary, Action::Primary.colors(p))
    } else {
        (
            Action::Secondary,
            Colors {
                fill: p.surface,
                text: p.text,
                border: Stroke::new(1.0, p.border),
            },
        )
    };
    let font = TextStyle::Button.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(label.into(), font, colors.text);
    if let Some(size) = size {
        job.wrap = egui::text::TextWrapping::truncate_at_width((size.x - 4.0).max(1.0));
    }
    let galley = ui.painter().layout_job(job);
    let size =
        size.unwrap_or_else(|| Vec2::new((galley.mesh_bounds.width() + 28.0).max(56.0), 32.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            6.0,
            colors.fill.blend(action.overlay(p, &response)),
            colors.border,
            egui::StrokeKind::Inside,
        );
        let origin = rect.center() - galley.mesh_bounds.center().to_vec2();
        ui.painter()
            .with_clip_rect(rect)
            .galley(origin, galley, colors.text);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn dialog_action_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let action = if primary {
        Action::Primary
    } else {
        Action::Secondary
    };
    button(ui, label, action, MIN_SIZE, false)
}

pub(crate) fn dialog_danger_button(ui: &mut Ui, label: &str) -> Response {
    button(ui, label, Action::Danger, MIN_SIZE, false)
}

pub(crate) fn dialog_submit_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    busy: bool,
) -> Response {
    let opacity = ui.opacity();
    ui.add_enabled_ui(enabled && !busy, |ui| {
        // A pending request blocks another click but still needs a legible
        // progress indicator. Keep the parent dialog's fade intact.
        if busy {
            ui.set_opacity(opacity * 0.85);
        }
        button(ui, label, Action::Primary, MIN_SIZE, busy)
    })
    .inner
}

pub(crate) fn wide_primary_button(ui: &mut Ui, label: &str, width: f32) -> Response {
    button(ui, label, Action::Primary, Vec2::new(width, 44.0), false)
}

fn button(ui: &mut Ui, label: &str, action: Action, minimum: Vec2, busy: bool) -> Response {
    let p = palette();
    let colors = action.colors(p);
    let font = if minimum.y > MIN_SIZE.y {
        FontId::proportional(16.0)
    } else {
        TextStyle::Button.resolve(ui.style())
    };
    let text = ui.painter().layout_no_wrap(label.into(), font, colors.text);
    let leading = if busy { 20.0 } else { 0.0 };
    let width = text.size().x + leading;
    let size = Vec2::new(width + 20.0, text.size().y + 8.0).max(minimum);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            rect.height() / 2.0,
            colors.fill.blend(action.overlay(p, &response)),
            colors.border,
            egui::StrokeKind::Inside,
        );
        let left = rect.center().x - width / 2.0;
        if busy {
            let center = egui::pos2(left + 7.0, rect.center().y);
            LoadingSpinner::new()
                .color(colors.text)
                .paint_at(ui, Rect::from_center_size(center, Vec2::splat(14.0)));
        }
        let y = visually_centered_text_y(rect.center().y, &text);
        ui.painter()
            .galley(egui::pos2(left + leading, y), text, colors.text);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_roles_use_neutral_actions_and_visible_danger_colors() {
        for p in [Palette::light(), Palette::dark()] {
            let primary = Action::Primary.colors(p);
            let secondary = Action::Secondary.colors(p);
            let danger = Action::Danger.colors(p);
            assert_eq!(
                primary.fill,
                Color32::from_gray(if p.dark { 245 } else { 31 })
            );
            assert_eq!(
                primary.text,
                Color32::from_gray(if p.dark { 23 } else { 255 })
            );
            assert_eq!(secondary.fill, Color32::TRANSPARENT);
            assert_eq!(secondary.border.width, 1.0);
            assert_eq!(secondary.text, p.text);
            assert_eq!(danger.fill, p.error);
            assert_eq!(danger.text, primary.text);
        }
    }

    #[test]
    fn hover_and_press_change_the_fill_without_moving_the_button() {
        use egui::{Event, Modifiers, PointerButton, RawInput, Shape};
        for action in [Action::Primary, Action::Secondary, Action::Danger] {
            let ctx = egui::Context::default();
            let draw = |events| {
                let mut bounds = Rect::NOTHING;
                let mut output = ctx.run_ui(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        bounds = button(ui, "OK", action, MIN_SIZE, false).rect;
                    },
                );
                output.textures_delta.clear();
                let shape = output
                    .shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        Shape::Rect(r) if r.rect == bounds => Some(r),
                        _ => None,
                    })
                    .expect("dialog button");
                assert_eq!(shape.corner_radius.nw, 16);
                (bounds, shape.fill)
            };
            let (bounds, initial) = draw(vec![]);
            let pos = bounds.center();
            let (hovered, hover) = draw(vec![Event::PointerMoved(pos)]);
            let (pressed, down) = draw(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]);
            assert_eq!(bounds, hovered);
            assert_eq!(bounds, pressed);
            assert_ne!(initial, hover);
            assert_ne!(hover, down);
        }
    }

    #[test]
    fn pending_submit_keeps_an_unpadded_label_and_space_for_the_spinner() {
        let ctx = egui::Context::default();
        let mut button = Rect::NOTHING;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let response = dialog_submit_button(ui, "Submit", true, true);
            assert!(!response.enabled());
            button = response.rect;
        });
        output.textures_delta.clear();
        let text = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Submit" => Some(t),
                _ => None,
            })
            .expect("submit label");
        assert!(text.pos.x >= button.left() + 30.0);
        assert!(text.pos.x + text.galley.size().x <= button.right() - 10.0);
    }
}
