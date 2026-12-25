//! Compact tooltips for actions and help icons. Document titles and rich previews keep
//! their own wrapping/interactive tooltips.
use crate::preferences::{ShortcutBindings, format_shortcut_label, shortcut_badge_label};
use egui::{Color32, FontId, Frame, KeyboardShortcut, Response, Tooltip, Ui, emath::RectAlign};

const BASE: Color32 = Color32::from_rgb(26, 28, 31);
const BADGE: Color32 = Color32::from_rgb(83, 85, 87);

enum TipKind {
    Action,
    Rail,
    Disabled,
    Help,
}

pub(crate) struct ActionTip<'a> {
    label: &'a str,
    keys: &'a [KeyboardShortcut],
}

impl<'a> From<&'a str> for ActionTip<'a> {
    fn from(label: &'a str) -> Self {
        Self { label, keys: &[] }
    }
}

impl<'a> ActionTip<'a> {
    pub(crate) fn shortcut(label: &'a str, bindings: &'a ShortcutBindings) -> Self {
        Self::keys(label, bindings.as_slice())
    }

    pub(crate) fn keys(label: &'a str, keys: &'a [KeyboardShortcut]) -> Self {
        Self { label, keys }
    }

    fn show(self, response: Response, kind: TipKind) -> Response {
        let disabled = matches!(kind, TipKind::Disabled);
        if response.enabled() == disabled {
            return response;
        }
        let rail = matches!(kind, TipKind::Rail);
        response.ctx.accesskit_node_builder(response.id, |node| {
            if node.description().is_none() {
                node.set_description(self.label);
            }
            if node.label().is_none_or(str::is_empty) && node.labelled_by().is_empty() {
                node.set_label(self.label);
            }
            if !self.keys.is_empty() {
                node.set_keyboard_shortcut(
                    self.keys
                        .iter()
                        .map(|k| format_shortcut_label(*k))
                        .collect::<Vec<_>>()
                        .join(" / "),
                );
            }
        });
        let help=matches!(kind,TipKind::Help);
        if help && response.clicked() {
            response.request_focus();
        }
        let force = help && (response.clicked() || response.has_focus());
        let mut tip = if force {Tooltip::for_widget(&response)} else if disabled {
            Tooltip::for_disabled(&response)
        } else {
            Tooltip::for_enabled(&response)
        };
        if !tip.popup.is_open() || response.is_pointer_button_down_on() {
            return response;
        }
        let dark = response.ctx.global_style().visuals.dark_mode;
        // A capsule for a single line, with a bounded radius for multi-line help.
        let radius = (9.0 * super::interface_size(1.0) + 6.0).round() as u8;
        let frame = Frame::NONE
            .fill(BASE)
            .corner_radius(radius)
            .shadow(egui::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(if dark { 95 } else { 42 }),
            });
        tip.popup = tip
            .popup
            .frame(frame)
            .align(if rail {
                RectAlign::RIGHT
            } else {
                RectAlign::BOTTOM
            })
            .gap(if rail { 4.0 } else { 2.0 });
        tip.show(|ui| self.paint(ui, dark, radius));
        response
    }

    fn paint(&self, ui: &mut Ui, dark: bool, radius: u8) {
        let scale = super::interface_size(1.0);
        let max_width = (ui.ctx().content_rect().width() - 16.0).max(80.0);
        let font = FontId::proportional(13.0 * scale);
        let label = ui.painter().layout(
            self.label.into(),
            font.clone(),
            Color32::WHITE,
            (max_width - 26.0).min(320.0 * scale),
        );
        let mut row_height = (18.0 * scale).max(label.size().y);
        let mut width = 13.0 + label.size().x;
        let mut badges = Vec::with_capacity(self.keys.len());
        // Measure each badge once. Wrapping never splits a shortcut or changes
        // its font, including bindings that contain a literal plus key.
        for key in self.keys {
            let text = ui.painter().layout_no_wrap(
                shortcut_badge_label(*key),
                font.clone(),
                Color32::WHITE,
            );
            let size = egui::vec2(
                (text.size().x + 12.0).max(18.0),
                (text.size().y + 2.0).max(18.0 * scale),
            );
            row_height = row_height.max(size.y);
            width += if badges.is_empty() { 8.0 } else { 4.0 };
            badges.push((egui::vec2(width, 0.0), size, text));
            width += size.x;
        }
        width += if badges.is_empty() { 13.0 } else { 6.0 };
        let mut height = row_height;
        if width > max_width && !badges.is_empty() {
            width = label.size().x + 26.0;
            let mut left = 13.0;
            let mut top = row_height + 4.0;
            let mut line_height = 0.0_f32;
            for (offset, size, _) in &mut badges {
                if line_height > 0.0 && left + size.x + 13.0 > max_width {
                    top += line_height + 4.0;
                    line_height = 0.0;
                    left = 13.0;
                }
                *offset = egui::vec2(left, top);
                line_height = line_height.max(size.y);
                width = width.max(left + size.x + 13.0);
                left += size.x + 4.0;
            }
            height = top + line_height;
        }
        let (_, rect) = ui.allocate_space(egui::vec2(width, height + 12.0));
        if dark {
            ui.painter().rect_stroke(
                rect,
                radius,
                (1.0, Color32::from_white_alpha(36)),
                egui::StrokeKind::Inside,
            );
        }
        let label_y = rect.top() + 6.0 + row_height / 2.0;
        let y = super::visually_centered_text_y(label_y, &label);
        ui.painter()
            .galley(egui::pos2(rect.left() + 13.0, y), label, Color32::WHITE);
        for (offset, size, text) in badges {
            let y = if offset.y == 0.0 {
                label_y
            } else {
                rect.top() + 6.0 + offset.y + size.y / 2.0
            };
            let center = egui::pos2(rect.left() + offset.x + size.x / 2.0, y);
            ui.painter().rect_filled(
                egui::Rect::from_center_size(center, size),
                size.y / 2.0,
                BADGE,
            );
            let y = super::visually_centered_text_y(center.y, &text);
            ui.painter().galley(
                egui::pos2(center.x - text.size().x / 2.0, y),
                text,
                Color32::WHITE,
            );
        }
    }
}

pub(crate) trait ActionTipExt {
    fn help_tip(self,label:&str)->Response;
    fn action_tip<'a>(self, tip: impl Into<ActionTip<'a>>) -> Response;
    fn rail_tip(self, tip: ActionTip<'_>) -> Response;
    fn disabled_action_tip(self, label: &str) -> Response;
}

impl ActionTipExt for Response {
    fn help_tip(self,label:&str)->Response{ActionTip::from(label).show(self,TipKind::Help)}
    fn action_tip<'a>(self, tip: impl Into<ActionTip<'a>>) -> Response {
        tip.into().show(self, TipKind::Action)
    }

    fn rail_tip(self, tip: ActionTip<'_>) -> Response {
        tip.show(self, TipKind::Rail)
    }

    fn disabled_action_tip(self, label: &str) -> Response {
        ActionTip::from(label).show(self, TipKind::Disabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Key, Modifiers, RawInput, Rect, Shape, pos2, vec2};

    #[test]
    fn shortcut_badges_wrap_without_shrinking_the_key_text() {
        let keys = ShortcutBindings::new(vec![
            KeyboardShortcut::new(Modifiers::CTRL, Key::Plus),
            KeyboardShortcut::new(Modifiers::SHIFT, Key::Slash),
        ]);
        for width in [165.0, 520.0] {
            let ctx = Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 220.0));
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| ActionTip::shortcut("Search in book", &keys).paint(ui, false, 14),
            );
            output.textures_delta.clear();
            let mut badges = Vec::new();
            let mut text = Vec::new();
            for clipped in output.shapes {
                match clipped.shape {
                    Shape::Rect(r) if r.fill == BADGE => badges.push(r.rect),
                    Shape::Text(t) => text.push(t),
                    _ => {}
                }
            }
            assert_eq!(badges.len(), 2);
            assert_eq!(text.len(), 3);
            for (badge, key) in badges.iter().zip(&text[1..]) {
                assert!(screen.contains_rect(*badge));
                assert!(key.galley.size().x < badge.width());
                assert_eq!(
                    key.galley.job.sections[0].format.font_id.size,
                    text[0].galley.job.sections[0].format.font_id.size
                );
            }
            assert_eq!(
                badges[0].top() > text[0].pos.y + text[0].galley.size().y,
                width < 200.0
            );
        }
    }

    #[test]
    fn long_help_and_disabled_actions_share_a_wrapped_tip() {
        for enabled in [true, false] {
            let ctx = Context::default();
            ctx.all_styles_mut(|style| {
                style.interaction.tooltip_delay = 0.0;
                style.animation_time = 0.0;
            });
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 240.0));
            let target = Rect::from_center_size(pos2(450.0, 46.0), vec2(16.0, 16.0));
            let help = "Choose a translation model with strong language skills and fast responses.\nSet reasoning effort to Low or None.";
            fn collect(shape: Shape, tips: &mut Vec<egui::epaint::RectShape>) {
                match shape {
                    Shape::Vec(shapes) => shapes.into_iter().for_each(|s| collect(s, tips)),
                    Shape::Rect(rect) if rect.fill == BASE => tips.push(rect),
                    _ => {}
                }
            }
            let mut tips = Vec::new();
            for pass in 0..6 {
                let mut output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        events: if pass == 1 {
                            vec![Event::PointerMoved(target.center())]
                        } else {
                            vec![]
                        },
                        time: Some(pass as f64 * 0.1),
                        ..Default::default()
                    },
                    |ui| {
                        if !enabled {
                            ui.disable();
                        }
                        let response =
                            ui.interact(target, egui::Id::unique("help"), egui::Sense::hover());
                        if enabled {
                            response.action_tip(help);
                        } else {
                            response.action_tip("Unavailable").disabled_action_tip(help);
                        }
                    },
                );
                output.textures_delta.clear();
                tips.clear();
                for shape in output.shapes {
                    collect(shape.shape, &mut tips);
                }
            }
            assert_eq!(tips.len(), 1, "enabled={enabled}");
            let tip = &tips[0];
            assert!(screen.contains_rect(tip.rect));
            assert!(tip.rect.width() <= 320.0 * super::super::interface_size(1.0) + 27.0);
            assert!(tip.rect.height() > 40.0);
            assert!(f32::from(tip.corner_radius.nw) < tip.rect.height() / 2.0);
        }
    }

    #[test]
    fn action_tips_follow_bindings_hover_delay_and_viewport_edges() {
        let ctx = Context::default();
        ctx.all_styles_mut(|style| {
            style.interaction.tooltip_delay = 0.4;
            style.animation_time = 0.0;
        });
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 160.0));
        let target = Rect::from_center_size(pos2(180.0, 138.0), vec2(32.0, 32.0));
        let keys = ShortcutBindings::new(vec![
            KeyboardShortcut::new(Modifiers::CTRL, Key::Slash),
            KeyboardShortcut::new(Modifiers::NONE, Key::A),
        ]);
        let frame = |time, pointer: Option<egui::Pos2>, bindings: &ShortcutBindings| {
            fn collect(shape: &Shape, rects: &mut Vec<(Color32, Rect)>) {
                match shape {
                    Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, rects)),
                    Shape::Rect(r) if r.fill == BASE || r.fill == BADGE => {
                        rects.push((r.fill, r.rect))
                    }
                    _ => {}
                }
            }
            let mut rects = Vec::new();
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    events: pointer.into_iter().map(Event::PointerMoved).collect(),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    ui.interact(target, egui::Id::unique("action"), egui::Sense::click())
                        .action_tip(ActionTip::shortcut("Search", bindings));
                },
            );
            for shape in &output.shapes {
                collect(&shape.shape, &mut rects);
            }
            output.textures_delta.clear();
            (
                rects,
                output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            )
        };
        let hover = target.center();
        frame(0.0, None, &keys);
        frame(0.1, Some(hover), &keys);
        assert!(frame(0.4, None, &keys).0.is_empty());
        frame(0.55, None, &keys);
        let (rects, _) = frame(0.65, None, &keys);
        let pill = rects.iter().find(|r| r.0 == BASE).expect("visible pill").1;
        assert!(screen.contains_rect(pill) && pill.bottom() <= target.top());
        assert!((pill.center().x - hover.x).abs() <= 1.0);
        assert_eq!(rects.iter().filter(|r| r.0 == BADGE).count(), 2);
        for pass in 1..=6 {
            frame(0.65 + f64::from(pass) * 0.05, None, &keys);
        }
        let (_, delay) = frame(1.0, None, &keys);
        assert!(delay > std::time::Duration::from_secs(10));
        let (plain, _) = frame(1.1, None, &ShortcutBindings::default());
        assert!(plain.iter().any(|r| r.0 == BASE));
        assert!(!plain.iter().any(|r| r.0 == BADGE));
        assert!(frame(1.2, Some(pos2(10.0, 10.0)), &keys).0.is_empty());
    }
}
