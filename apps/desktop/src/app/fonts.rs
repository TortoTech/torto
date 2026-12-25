use super::DesktopApp;
use crate::preferences::AppLanguage;
use crate::ui::{ToastKind, dialog_action_button, show_toast_with_actions};

enum FontAction {
    Apply,
    Retry,
    Later,
}

impl DesktopApp {
    pub(super) fn font_notice(&mut self, ctx: &egui::Context) {
        if self.settings_visible()
            || self.view.feedback.is_open()
            || self.shelf.opening_visible()
            || self.view.font_notice_dismissed == Some(self.fonts.revision)
        {
            return;
        }
        let Some(reader) = self.view.reader.as_ref() else {
            return;
        };
        if reader.has_status_notice() {
            return;
        }
        let missing = reader.missing_font_resources();
        let ready = self.fonts.settled()
            && self.fonts.preload_ready()
            && reader.needs_available_fonts(&self.fonts.statuses)
            && (!missing || self.fonts.is_family_ready("LXGW WenKai GB Screen"));
        if !ready && !missing {
            return;
        }
        let failed = self
            .fonts
            .statuses
            .iter()
            .any(|status| matches!(status, crate::fonts::Status::Failed(_)));
        match show_font_notice(ctx, self.settings.applied().language, ready, failed) {
            Some(FontAction::Apply) => {
                if let Some(reader) = self.view.reader.as_mut() {
                    reader.apply_downloaded_fonts();
                }
            }
            Some(FontAction::Retry) => self.fonts.retry(),
            Some(FontAction::Later) => self.view.font_notice_dismissed = Some(self.fonts.revision),
            None => {}
        }
    }
}

fn show_font_notice(
    ctx: &egui::Context,
    language: AppLanguage,
    ready: bool,
    failed: bool,
) -> Option<FontAction> {
    let (message, kind) = if ready {
        (
            language.text("默认字体下载完成", "Default fonts downloaded"),
            ToastKind::Neutral,
        )
    } else {
        (
            language.text("此 PDF 缺少可用字体，部分文字可能显示不全。默认字体就绪后可应用修复", "This PDF needs a missing font. Apply the default fonts when ready to restore its text"),
            ToastKind::Error,
        )
    };
    let mut action = None;
    let closed = show_toast_with_actions(
        ctx,
        "reader-font-notice",
        message,
        kind,
        egui::vec2(-18.0, 62.0),
        !ready,
        |ui| {
            // An optional font can fail even when the defaults are ready to apply.
            if ready {
                if dialog_action_button(ui, language.text("应用", "Apply"), true).clicked() {
                    action = Some(FontAction::Apply);
                }
            } else if failed
                && dialog_action_button(ui, language.text("重试下载", "Retry download"), true)
                    .clicked()
            {
                action = Some(FontAction::Retry);
            }
            if dialog_action_button(ui, language.text("稍后", "Later"), false).clicked() {
                action = Some(FontAction::Later);
            }
        },
    );
    if closed {
        Some(FontAction::Later)
    } else {
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_notice_places_one_primary_action_to_the_right_of_later() {
        for language in [AppLanguage::SimplifiedChinese, AppLanguage::English] {
            for (ready, failed) in [(true, false), (true, true), (false, true), (false, false)] {
                let ctx = egui::Context::default();
                // Paint the frame directly instead of grouping it with the popup shadow.
                ctx.all_styles_mut(|style| style.visuals.popup_shadow = Default::default());
                let draw = |time| {
                    let input = egui::RawInput {
                        time: Some(time),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(720.0, 520.0),
                        )),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |_| {
                        assert!(show_font_notice(&ctx, language, ready, failed).is_none());
                    })
                };
                draw(0.0).drop_without_applying_deltas();
                draw(0.5).drop_without_applying_deltas();
                let mut output = draw(1.0);
                output.textures_delta.clear();
                let card = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.corner_radius.nw == 8 => Some(rect),
                        _ => None,
                    })
                    .expect("notification card");
                let p = crate::ui::palette();
                assert_eq!(card.fill, if ready { p.surface } else { p.error_fill });
                assert_eq!(
                    card.stroke.color,
                    if ready { p.border } else { p.error_stroke }
                );
                let label = |name: &str| {
                    output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == name => {
                            Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
                        }
                        _ => None,
                    })
                };
                let later = label(language.text("稍后", "Later")).unwrap();
                let apply = label(language.text("应用", "Apply"));
                let retry = label(language.text("重试下载", "Retry download"));
                assert_eq!(apply.is_some(), ready);
                assert_eq!(retry.is_some(), !ready && failed);
                if let Some(primary) = apply.or(retry) {
                    assert!(primary.left() > later.right());
                    assert!((primary.center().y - later.center().y).abs() < 2.0);
                }
            }
        }
    }
}
