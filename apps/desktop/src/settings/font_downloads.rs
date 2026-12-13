use super::SettingsFeature;
use crate::fonts::Status;
use crate::ui::{ActionTipExt as _, palette};

pub(super) fn show(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let fonts = &crate::fonts::catalog::catalog().fonts;
    let mut shown_any = false;
    for (index, asset) in fonts.iter().enumerate() {
        let Some(status) = state.font_statuses.get(index) else {
            continue;
        };
        if *status == Status::Ready || (!asset.preload && *status == Status::Pending) {
            continue;
        }
        if !shown_any {
            ui.add_space(10.0);
            shown_any = true;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(asset.label());
            let response = ui.colored_label(palette().muted, status.label(language));
            if let Status::Failed(error) = status {
                response.action_tip(error.as_str());
                if super::egui_view::secondary_button(ui, language.text("重试", "Retry")).clicked() {
                    state.font_retry_requested = true;
                }
            }
        });
    }
}
