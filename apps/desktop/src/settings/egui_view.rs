use crate::ui::{ActionTipExt as _, selector};
use egui::{Align2, Color32, Response, RichText, Vec2};


use super::{
    ProviderModelsRequest, SettingsFeature, SettingsTab, ShortcutAction, ShortcutCaptureTarget,
};
use crate::plugins::{
    AiModelConfig, AiProviderKind, PdfOcrProviderKind, PluginSettings, ReasoningEffort,
    TARGET_LANGUAGE_SYSTEM,
    TranslationMode,
};
use crate::preferences::{
    AppLanguage, AppTheme, MAX_SHORTCUT_KEYS, SYSTEM_INTERFACE_FONT,
    shortcut_chord_key_count,
};
use crate::shelf::SyncButtonState;
use crate::sync::CloudProviderKind;
use crate::ui::{
    Icon, choice_icon_button, hint_icon, icon_button, navigation_button,
    palette, small_icon_button, theme_option,
};

const SETTINGS_SELECT_WIDTH: f32 = 156.0;
const SETTINGS_MODEL_SELECT_WIDTH: f32 = 280.0;
const SETTINGS_FONT_SELECT_WIDTH: f32 = 260.0;
const SETTINGS_SCROLLBAR_GUTTER: f32 = 14.0;
const SHORTCUT_CONTROL_WIDTH: f32 = 118.0;
const SHORTCUT_CONTROL_HEIGHT: f32 = 30.0;

#[derive(Clone)]
struct ConfiguredModel {
    provider_id: String,
    provider_name: String,
    kind: AiProviderKind,
    model: String,
}

pub(crate) fn settings_overlay(
    ctx: &egui::Context,
    state: &mut SettingsFeature,
    sync_status: &SyncButtonState,
) {
    let visible = ctx.animate_bool_with_time(
        egui::Id::unique("settings-overlay-motion"),
        state.is_open(),
        0.18,
    );
    if visible <= f32::EPSILON {
        return;
    }
    // animate_bool_with_time requests frames only while opening/closing.
    // A settled, visible settings dialog must be allowed to sleep.

    let screen = crate::ui::overlay_rect(ctx);
    let modal_size = Vec2::new(
        (screen.width() - 40.0)
            .clamp(420.0, 720.0)
            .min(screen.width()),
        (screen.height() - 40.0)
            .clamp(380.0, 540.0)
            .min(screen.height()),
    );
    let offset = Vec2::new(0.0, (1.0 - visible) * 12.0);
    let modal_id = egui::Id::unique("settings-modal");
    let modal_area = crate::ui::modal_area(ctx, modal_id).anchor(
        Align2::CENTER_CENTER,
        screen.center() - ctx.content_rect().center() + offset,
    );
    let response = crate::ui::modal(ctx, modal_id, 0.46 * visible)
        .area(modal_area)
        .frame(
            egui::Frame::new()
                .fill(palette().surface)
                .stroke(egui::Stroke::NONE)
                .corner_radius(12)
                .inner_margin(0),
        )
        .show(ctx, |ui| {
            ui.visuals_mut().interact_cursor = Some(egui::CursorIcon::PointingHand);
            ui.set_width(modal_size.x);
            ui.set_height(modal_size.y);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.style_mut().visuals.widgets.hovered.expansion = 0.0;
            ui.style_mut().visuals.widgets.active.expansion = 0.0;
            ui.style_mut().visuals.widgets.open.expansion = 0.0;
            let sidebar_width = 144.0_f32.min(modal_size.x * 0.32);
            let content_width = (modal_size.x - sidebar_width).max(1.0);
            ui.allocate_ui_with_layout(
                modal_size,
                egui::Layout::left_to_right(egui::Align::Min),
                |ui| {
                    egui::Frame::new()
                        .fill(palette().sidebar)
                        .corner_radius(egui::CornerRadius {
                            nw: 12,
                            ne: 0,
                            sw: 12,
                            se: 0,
                        })
                        .inner_margin(egui::Margin::same(14))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                            ui.set_width((sidebar_width - 28.0).max(1.0));
                            ui.set_height((modal_size.y - 28.0).max(1.0));
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                settings_sidebar(ui, state);
                            });
                        });
                    egui::Frame::new()
                        .fill(palette().surface)
                        .corner_radius(egui::CornerRadius {
                            nw: 0,
                            ne: 12,
                            sw: 0,
                            se: 12,
                        })
                        .inner_margin(egui::Margin::symmetric(20, 16))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                            ui.set_width((content_width - 40.0).max(1.0));
                            ui.set_height((modal_size.y - 32.0).max(1.0));
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                 settings_content(ui, state, sync_status);
                            });
                        });
                },
            );
        });
    ctx.layer_painter(response.response.layer_id).rect_stroke(
        response.response.rect,
        12,
        egui::Stroke::new(1.0, palette().border),
        egui::StrokeKind::Inside,
    );
    if response.should_close() {
        state.close_and_apply();
    }
}

fn settings_sidebar(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    ui.heading(
        RichText::new(state.draft_language.text("设置", "Settings"))
            .size(crate::ui::scaled_font_size(19.0))
            .color(palette().text),
    );
    ui.add_space(18.0);
    for (tab, glyph, zh, en) in [
        (SettingsTab::System, Icon::Settings, "系统", "System"),
        (
            SettingsTab::Typography,
            Icon::BookOpen,
            "AI 排版",
            "AI layout",
        ),
        (
            SettingsTab::Shortcuts,
            Icon::Keyboard,
            "快捷键",
            "Shortcuts",
        ),
        (SettingsTab::Ai, Icon::Server, "AI 提供商", "AI providers"),
        (SettingsTab::AiChat, Icon::Bot, "对话", "Chat"),
        (
            SettingsTab::Translation,
            Icon::Languages,
            "翻译",
            "Translation",
        ),
        (SettingsTab::Ocr, Icon::ScanText, "PDF OCR", "PDF OCR"),
        (SettingsTab::Cloud, Icon::Cloud, "云同步", "Cloud sync"),
        (SettingsTab::About, Icon::Info, "关于", "About"),
    ] {
        let selected = state.settings_tab == tab;
        if navigation_button(ui, glyph, state.draft_language.text(zh, en), selected).clicked() {
            state.settings_tab = tab;
            state.capturing_shortcut = None;
        }
        ui.add_space(3.0);
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the settings shell keeps its tab routing and content together"
)]
fn settings_content(ui: &mut egui::Ui, state: &mut SettingsFeature, sync_status: &SyncButtonState) {
    const HEADER_HEIGHT: f32 = 42.0;

    let available = ui.available_size();
    ui.spacing_mut().item_spacing.y = 0.0;

    ui.allocate_ui_with_layout(
        Vec2::new(available.x, HEADER_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let title = match state.settings_tab {
                SettingsTab::System => state.draft_language.text("系统", "System"),
                SettingsTab::Typography => state.draft_language.text("AI 排版", "AI layout"),
                SettingsTab::Shortcuts => state.draft_language.text("快捷键", "Shortcuts"),
                SettingsTab::Ai => state.draft_language.text("AI 提供商", "AI providers"),
                SettingsTab::AiChat => state.draft_language.text("对话", "Chat"),
                SettingsTab::Ocr => "PDF OCR",
                SettingsTab::Translation => state.draft_language.text("翻译", "Translation"),
                SettingsTab::Cloud => state.draft_language.text("云同步", "Cloud sync"),
                SettingsTab::About => state.draft_language.text("关于", "About"),
            };
            ui.heading(
                RichText::new(title)
                    .size(crate::ui::scaled_font_size(18.0))
                    .color(palette().text),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, Icon::X)
                    .action_tip(state.draft_language.text("关闭", "Close"))
                    .clicked()
                {
                    state.close_and_apply();
                }
            });
        },
    );
    ui.separator();
    if state.settings_tab == SettingsTab::Shortcuts
        && let Some(error) = &state.error
    {
        ui.add_space(8.0);
        ui.colored_label(palette().error, error);
        ui.add_space(4.0);
    }
    let body_height = ui.available_height().max(120.0);
    configure_settings_scrollbar(ui);
    egui::ScrollArea::vertical()
        .max_height(body_height)
        .min_scrolled_height(body_height)
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| {
            let content_width = (ui.available_width() - SETTINGS_SCROLLBAR_GUTTER).max(1.0);
            ui.set_width(content_width);
            ui.add_space(12.0);
            if let Some(error) = &state.credential_error {
                ui.colored_label(palette().error, error);
                let language = state.draft_language;
                if ui.add_enabled_ui(!state.credentials_task.is_pending(), |ui| {
                    crate::ui::dialog_action_button(
                        ui, language.text("重试读取凭据", "Retry reading credentials"), true,
                    )
                }).inner.clicked() {
                    state.credentials_task.begin(state.applied.sync_settings.clone());
                }
                if crate::ui::dialog_danger_button(
                    ui, language.text("放弃更改", "Discard changes"),
                ).clicked() {
                    state.close_overlay();
                }
                ui.add_space(12.0);
            }
            ui.add_enabled_ui(!state.credentials_task.is_pending(), |ui| {
                ui.vertical(|ui| match state.settings_tab {
                    SettingsTab::System => system_settings(ui, state),
                    SettingsTab::Typography => typography_settings(ui, state),
                    SettingsTab::Shortcuts => shortcut_settings(ui, state),
                    SettingsTab::Ai => ai_provider_settings(ui, state),
                    SettingsTab::AiChat => ai_chat_settings(ui, state),
                    SettingsTab::Ocr => ocr_settings(ui, state),
                    SettingsTab::Translation => translation_settings(ui, state),
                    SettingsTab::Cloud => cloud_settings(ui, state, sync_status),
                    SettingsTab::About => about_settings(ui, state),
                });
            });
            if state.settings_tab != SettingsTab::Shortcuts
                && let Some(error) = &state.error
            {
                ui.add_space(8.0);
                ui.colored_label(palette().error, error);
            }
            ui.add_space(12.0);
        });
}

fn shortcut_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    capture_shortcut_input(ui, state);
    let language = state.draft_language;
    shortcut_group(
        ui,
        state,
        "layout-shortcuts-grid",
        language.text("布局", "Layout"),
        &[
            (
                ShortcutAction::Fullscreen,
                language.text("全屏", "Fullscreen"),
            ),
            (
                ShortcutAction::ToggleLeftSidebar,
                language.text("切换左侧栏", "Toggle left sidebar"),
            ),
            (
                ShortcutAction::ToggleRightSidebar,
                language.text("切换对话框", "Toggle chat panel"),
            ),
        ],
    );
    ui.add_space(12.0);
    shortcut_group(
        ui,
        state,
        "system-shortcuts-grid",
        language.text("系统", "System"),
        &[
            (
                ShortcutAction::OpenBookNewWindow,
                ShortcutAction::OpenBookNewWindow.label(language),
            ),
            (
                ShortcutAction::ImportBooks,
                language.text("导入书籍", "Import books"),
            ),
            (
                ShortcutAction::OpenSettings,
                language.text("打开设置", "Open settings"),
            ),
            (
                ShortcutAction::ReturnToShelf,
                language.text("返回", "Back"),
            ),
            (ShortcutAction::ShelfForward, language.text("前进", "Forward")),
            (
                ShortcutAction::OpenFeedback,
                language.text("反馈问题", "Report an issue"),
            ),
        ],
    );
    ui.add_space(12.0);
    shortcut_group(
        ui,
        state,
        "operation-shortcuts-grid",
        language.text("操作", "Actions"),
        &[
            (
                ShortcutAction::PreviousPageOrParagraph,
                language.text("上一页/段", "Previous page/paragraph"),
            ),
            (
                ShortcutAction::NextPageOrParagraph,
                language.text("下一页/段", "Next page/paragraph"),
            ),
            (
                ShortcutAction::PreviousSection,
                language.text("上一节", "Previous section"),
            ),
            (
                ShortcutAction::NextSection,
                language.text("下一节", "Next section"),
            ),
            (ShortcutAction::Search, language.text("搜索", "Search")),
            (ShortcutAction::Copy, language.text("复制", "Copy")),
            (
                ShortcutAction::FocusChat,
                language.text("聚焦对话输入", "Focus chat input"),
            ),
            (
                ShortcutAction::ToggleTranslation,
                language.text("翻译开关", "Toggle translation"),
            ),
        ],
    );
    ui.add_space(12.0);
    focus_shortcut_group(ui, state, language);
    ui.add_space(12.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if secondary_button(ui, language.text("恢复默认", "Restore defaults")).clicked() {
            state.draft_shortcuts = crate::preferences::ShortcutPreferences::default();
            state.capturing_shortcut = None;
            state.error = None;
        }
    });
    if state.draft_shortcuts.has_conflicts() {
        ui.add_space(8.0);
        ui.colored_label(
            palette().error,
            language.text(
                "快捷键存在重复，请重新设置冲突项",
                "Some shortcuts conflict. Reassign the conflicting actions.",
            ),
        );
    }
    if state.draft_shortcuts.has_oversized_chords() {
        ui.add_space(8.0);
        ui.colored_label(
            palette().error,
            language.text(
                "快捷键最多支持三个按键",
                "Shortcuts support up to three keys.",
            ),
        );
    }
}

fn focus_shortcut_group(ui: &mut egui::Ui, state: &mut SettingsFeature, language: AppLanguage) {
    shortcut_group(
        ui,
        state,
        "focus-shortcuts-grid",
        language.text("专注模式", "Focus mode"),
        &[
            (
                ShortcutAction::FocusActions,
                language.text("唤起工具栏", "Open action toolbar"),
            ),
            (
                ShortcutAction::FocusHighlight,
                language.text("高亮段落", "Highlight paragraph"),
            ),
            (
                ShortcutAction::FocusNote,
                language.text("写想法", "Write a note"),
            ),
            (
                ShortcutAction::FocusStructure,
                language.text("按句分段", "Split by sentence"),
            ),
            (
                ShortcutAction::FocusTableChart,
                language.text("可视化当前块", "Visualize current block"),
            ),
            (
                ShortcutAction::FocusImagePreview,
                language.text("预览图表", "Preview figure or table"),
            ),
            (
                ShortcutAction::FocusFootnotes,
                language.text("预览注释", "Preview annotations"),
            ),
            (
                ShortcutAction::FocusExtendSelectionPrevious,
                language.text("向上扩展选区", "Extend selection upward"),
            ),
            (
                ShortcutAction::FocusExtendSelectionNext,
                language.text("向下扩展选区", "Extend selection downward"),
            ),
            (
                ShortcutAction::FocusFirstParagraph,
                language.text("聚焦第一段", "Focus first paragraph"),
            ),
            (
                ShortcutAction::FocusLastParagraph,
                language.text("聚焦最后一段", "Focus last paragraph"),
            ),
        ],
    );
}

fn shortcut_group(
    ui: &mut egui::Ui,
    state: &mut SettingsFeature,
    grid_id: &'static str,
    title: &str,
    actions: &[(ShortcutAction, &str)],
) {
    settings_card(ui, |ui| {
        settings_module_label(ui, title);
        ui.add_space(4.0);
        let label_width = actions.iter().fold(shortcut_label_min_width(), |width, &(_, label)| {
            width.max(settings_label_galley(ui, label).size().x)
        });
        ui.push_id(grid_id, |ui| {
            ui.spacing_mut().item_spacing.y = 12.0;
            for &(action, label) in actions {
                shortcut_binding_row(ui, state, action, label, label_width);
            }
        });
    });
}

fn shortcut_help_text(action: ShortcutAction, language: AppLanguage) -> Option<&'static str> {
    match action {
        ShortcutAction::FocusChat => Some(language.text(
            "打开并聚焦输入框、划选时引用文字、在正文与输入框间切焦点",
            "Open and focus chat input, quote selection, or switch focus between page and input",
        )),
        _ => None,
    }
}

fn shortcut_label_min_width() -> f32 {
    crate::ui::scaled_font_size(12.0) * 6.0
}

fn shortcut_binding_row(
    ui: &mut egui::Ui,
    state: &mut SettingsFeature,
    action: ShortcutAction,
    label: &str,
    label_width: f32,
) {
    let language = state.draft_language;
    let bindings = action.mouse_bindings(&state.draft_shortcuts)
        .iter().map(|binding| binding.label(language).to_owned())
        .chain(action.bindings(&state.draft_shortcuts).iter()
            .map(|&key| shortcut_display_label(ui.ctx(), key)))
        .collect::<Vec<_>>();
    let mut remove_index = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 24.0;
        settings_row_label_sized(ui, label, label_width, SHORTCUT_CONTROL_HEIGHT);
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
        for (index, shortcut) in bindings.iter().enumerate() {
            let target = ShortcutCaptureTarget {
                action,
                slot: Some(index),
            };
            let capturing = state.capturing_shortcut == Some(target);
            let label = if capturing {
                let modifiers = ui.input(|input| canonical_shortcut_modifiers(input.modifiers));
                shortcut_capture_label(ui.ctx(), language, modifiers)
            } else {
                shortcut.clone()
            };
            let response = ui
                .add_sized(
                    [SHORTCUT_CONTROL_WIDTH, SHORTCUT_CONTROL_HEIGHT],
                    egui::Button::new(RichText::new(label).color(if capturing {
                        palette().on_accent
                    } else {
                        palette().text
                    }))
                    .fill(if capturing {
                        palette().accent_solid
                    } else {
                        palette().surface_muted
                    })
                    .stroke(egui::Stroke::new(
                        1.0,
                        if capturing {
                            palette().accent_solid
                        } else {
                            palette().border
                        },
                    ))
                    .corner_radius(6),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if !capturing && crate::ui::corner_remove_button(
                ui,
                response.rect,
                ui.scope_id().with(("shortcut-remove", action, index)),
                language.text("移除此快捷键", "Remove shortcut"),
            ).is_some_and(|badge| badge.clicked()) {
                remove_index = Some(index);
            } else if response.clicked() && !(action == ShortcutAction::OpenBookNewWindow
                && ui.input(|i| i.modifiers.shift)) {
                state.capturing_shortcut = if capturing { None } else { Some(target) };
                state.error = None;
            }
        }
        if bindings.len() < crate::preferences::MAX_SHORTCUT_BINDINGS_PER_ACTION {
            let add_target = ShortcutCaptureTarget { action, slot: None };
            let capturing_add = state.capturing_shortcut == Some(add_target);
            let add_btn = if !capturing_add && !bindings.is_empty() {
                small_icon_button(ui, Icon::Plus)
            } else {
                let label = if capturing_add {
                    let modifiers = ui.input(|input| canonical_shortcut_modifiers(input.modifiers));
                    shortcut_capture_label(ui.ctx(), language, modifiers)
                } else {
                    language.text("未绑定", "Unbound").to_string()
                };
                let colors = palette();
                ui.add_sized(
                    [SHORTCUT_CONTROL_WIDTH, SHORTCUT_CONTROL_HEIGHT],
                    egui::Button::new(RichText::new(label).color(if capturing_add {
                        colors.on_accent
                    } else {
                        colors.muted
                    }))
                    .fill(if capturing_add { colors.accent_solid } else { colors.surface_muted })
                    .stroke(egui::Stroke::new(
                        1.0,
                        if capturing_add { colors.accent_solid } else { colors.border },
                    ))
                    .corner_radius(6),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
            }
            .action_tip(language.text("添加快捷键", "Add shortcut"));
            if add_btn.clicked() {
                state.capturing_shortcut = if capturing_add {
                    None
                } else {
                    Some(add_target)
                };
                state.error = None;
            }
        }
        if let Some(help) = shortcut_help_text(action, language) {
            settings_help_icon(ui, help);
        }
    });
    if let Some(index) = remove_index {
        action.remove_binding(&mut state.draft_shortcuts, index);
        if state
            .capturing_shortcut
            .is_some_and(|target| target.action == action)
        {
            state.capturing_shortcut = None;
        }
        state.error = None;
    }
}

fn shortcut_display_label(_ctx: &egui::Context, shortcut: egui::KeyboardShortcut) -> String {
    crate::preferences::format_shortcut_label(shortcut)
}

fn shortcut_capture_label(
    _ctx: &egui::Context,
    language: AppLanguage,
    modifiers: egui::Modifiers,
) -> String {
    if shortcut_chord_key_count(modifiers) > MAX_SHORTCUT_KEYS {
        return language.text("最多支持三个按键", "Up to three keys").into();
    }
    let modifiers = crate::preferences::format_modifiers_label(modifiers);
    if modifiers.is_empty() {
        language.text("请按快捷键…", "Press shortcut…").into()
    } else if cfg!(target_os = "macos") {
        format!("{modifiers}…")
    } else {
        format!("{modifiers}+…")
    }
}

fn capture_shortcut_input(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let Some(target) = state.capturing_shortcut else {
        return;
    };
    let action = target.action;
    if action == ShortcutAction::OpenBookNewWindow
        && let Some(binding) = ui.input(|input| input.events.iter().find_map(|event| {
            if let egui::Event::PointerButton { button, modifiers, pressed: false, .. } = event {
                crate::preferences::BookMouseShortcut::from_click(*button, *modifiers)
            } else {
                None
            }
        }))
    {
        action.set_mouse_binding(&mut state.draft_shortcuts, target.slot, binding);
        state.capturing_shortcut = None;
        state.error = None;
        return;
    }
    let captured = ui.input_mut(|input| {
        let captured = input.events.iter().find_map(|event| {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                return None;
            };
            if should_ignore_shortcut_capture_key(action, *key) {
                return None;
            }
            Some((*key, *modifiers))
        });
        if let Some((key, modifiers)) = captured {
            input.consume_key(modifiers, key);
        }
        captured
    });
    let Some((key, modifiers)) = captured else {
        return;
    };
    if key == egui::Key::Escape {
        state.capturing_shortcut = None;
        return;
    }
    let modifiers = if action == ShortcutAction::FocusFootnotes && key == egui::Key::AltLeft {
        egui::Modifiers::NONE
    } else {
        canonical_shortcut_modifiers(modifiers)
    };
    if shortcut_chord_key_count(modifiers) > MAX_SHORTCUT_KEYS {
        state.error = Some(
            state
                .draft_language
                .text(
                    "快捷键最多支持三个按键",
                    "Shortcuts support up to three keys.",
                )
                .into(),
        );
        return;
    }
    let candidate = egui::KeyboardShortcut::new(modifiers, key);
    if let Some(conflict_action) = action.find_conflict(&state.draft_shortcuts, candidate) {
        let key_text = crate::preferences::format_shortcut_label(candidate);
        let conflict_name = conflict_action.label(state.draft_language);
        state.error = Some(match state.draft_language {
            AppLanguage::English => {
                format!("Shortcut {key_text} conflicts with \"{conflict_name}\".")
            }
            _ => format!("快捷键 {key_text} 与「{conflict_name}」冲突"),
        });
        state.capturing_shortcut = None;
        return;
    }
    action.set_binding(&mut state.draft_shortcuts, target.slot, candidate);
    state.capturing_shortcut = None;
    state.error = None;
}

fn is_shortcut_modifier_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::ShiftLeft
            | egui::Key::ShiftRight
            | egui::Key::ControlLeft
            | egui::Key::ControlRight
            | egui::Key::AltLeft
            | egui::Key::AltRight
            | egui::Key::SuperLeft
            | egui::Key::SuperRight
    )
}

fn should_ignore_shortcut_capture_key(action: ShortcutAction, key: egui::Key) -> bool {
    is_shortcut_modifier_key(key)
        && !(action == ShortcutAction::FocusFootnotes && key == egui::Key::AltLeft)
}

fn canonical_shortcut_modifiers(modifiers: egui::Modifiers) -> egui::Modifiers {
    egui::Modifiers {
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        shift: modifiers.shift,
        mac_cmd: modifiers.mac_cmd,
        command: modifiers.command && !modifiers.ctrl && !modifiers.mac_cmd,
    }
}

fn about_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    settings_card(ui, |ui| {
        egui::Grid::new("about-settings-grid")
            .num_columns(2)
            .spacing([28.0, 12.0])
            .show(ui, |ui| {
                field_label(ui, state.draft_language.text("应用", "Application"));
                ui.label(RichText::new("Torto · 小龟阅读").color(palette().text));
                ui.end_row();
                field_label(ui, state.draft_language.text("版本", "Version"));
                ui.label(RichText::new(env!("CARGO_PKG_VERSION")).color(palette().text));
                ui.end_row();
            });

        ui.add_space(14.0);
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if crate::updater::manual_updates_supported() {
            ui.horizontal(|ui| {
                field_label(ui, state.draft_language.text("接受Beta版更新", "Receive Beta updates"));
                let mut enabled = state.accept_beta_updates;
                if toggle_switch(ui, &mut enabled).changed() {
                    state.set_beta_updates(enabled);
                }
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let checking = matches!(
                    state.update_check_status,
                    super::UpdateCheckStatus::Checking
                );
                let check = ui.add_enabled_ui(!checking, |ui| {
                    secondary_button_sized(
                        ui,
                        if checking {
                            state.draft_language.text("检查中...", "Checking...")
                        } else {
                            state.draft_language.text("检查", "Check")
                        },
                        72.0,
                    )
                });
                if check.inner.clicked() {
                    state.update_check_requested = true;
                    state.update_check_status = super::UpdateCheckStatus::Checking;
                }
                let update_available = matches!(
                    state.update_check_status,
                    super::UpdateCheckStatus::Available(_)
                );
                let update = ui.add_enabled_ui(update_available, |ui| {
                    secondary_button_sized(ui, state.draft_language.text("更新", "Update"), 72.0)
                });
                if update.inner.clicked() {
                    state.update_requested = true;
                }
            });
        } else {
            #[cfg(target_os = "windows")]
            ui.label(
                RichText::new(state.draft_language.text(
                    "更新由 Microsoft Store 管理。",
                    "Updates are managed by Microsoft Store.",
                ))
                .color(palette().muted),
            );
        }

        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        if crate::updater::manual_updates_supported() {
            ui.add_space(8.0);
            match &state.update_check_status {
                super::UpdateCheckStatus::Idle | super::UpdateCheckStatus::Checking => {}
                super::UpdateCheckStatus::UpToDate => {
                    ui.colored_label(
                        palette().accent_text,
                        state
                            .draft_language
                            .text("当前已是最新版本。", "Torto is up to date."),
                    );
                }
                super::UpdateCheckStatus::Available(version) => {
                    ui.colored_label(
                        palette().accent_text,
                        format!(
                            "{} {version}",
                            state.draft_language.text("发现新版本", "Update available")
                        ),
                    );
                }
                super::UpdateCheckStatus::Failed(error) => {
                    ui.colored_label(
                        palette().error,
                        format!(
                            "{}: {error}",
                            state
                                .draft_language
                                .text("检查更新失败", "Update check failed")
                        ),
                    );
                }
            }
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        ui.label(
            RichText::new(state.draft_language.text(
                "当前平台暂不支持应用内自动更新。",
                "In-app updates are not available on this platform yet.",
            ))
            .color(palette().muted),
        );
    });
}

// Keep the settings grid aligned while sharing the reader's selector visuals.
fn settings_selector(
    ui: &mut egui::Ui,
    id_salt: impl egui::AsIdSalt,
    width: f32,
    selected: impl AsRef<str>,
    content: impl FnOnce(&mut egui::Ui),
) {
    let selected = selected.as_ref();
    let button = ui
        .push_id(id_salt, |ui| {
            selector::button(ui, selected, selected, Some(width))
        })
        .inner;
    selector::menu(&button, width, |ui| {
        let screen = ui.ctx().content_rect();
        let space = (button.rect.top() - screen.top()).max(screen.bottom() - button.rect.bottom());
        egui::ScrollArea::vertical()
            .max_height((space - 32.).clamp(80., 320.))
            .auto_shrink([false, true])
            .show(ui, content);
    });
}

#[allow(
    clippy::too_many_lines,
    reason = "reader preferences are rendered as one cohesive settings grid"
)]
fn system_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    settings_card(ui, |ui| {
        egui::Grid::new("system-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_row_label(ui, state.draft_language.text("界面主题", "Interface theme"));
                settings_choice_row(ui, |ui| {
                    for theme in [AppTheme::System, AppTheme::Light, AppTheme::Dark] {
                        let (glyph, label) = theme_option(state.draft_language, theme);
                        if choice_icon_button(ui, glyph, label, state.draft_theme == theme)
                            .clicked()
                        {
                            state.draft_theme = theme;
                            crate::ui::set_theme(ui.ctx(), theme);
                            crate::ui::apply_visuals(ui.ctx(), &crate::ui::palette());
                            ui.ctx().request_repaint();
                        }
                    }
                });
                ui.end_row();

                settings_row_label(ui, state.draft_language.text("界面语言", "Language"));
                settings_row_control_sized(ui, SETTINGS_FONT_SELECT_WIDTH, |ui| {
                    let follow_system_label =
                        state.draft_language.text("跟随系统", "Follow system");
                    settings_selector(
                        ui,
                        "settings-language",
                        SETTINGS_FONT_SELECT_WIDTH,
                        match state.draft_language {
                            AppLanguage::System => follow_system_label,
                            lang => lang.name(),
                        },
                        |ui| {
                            selector::value(
                                ui,
                                &mut state.draft_language,
                                AppLanguage::System,
                                follow_system_label,
                            );
                            for lang in rebook_app_core::preferences::LANGUAGES {
                                selector::value(ui, &mut state.draft_language, lang, lang.name());
                            }
                        },
                    );
                });
                ui.end_row();

                let families = crate::ui::available_interface_font_families(ui.ctx());
                font_family_row(
                    ui,
                    state.draft_language.text("界面字体", "Interface font"),
                    "settings-interface-font",
                    &mut state.draft_interface_typography.font_family,
                    &families,
                    Some(state.draft_language),
                );
                settings_slider_row(
                    ui,
                    state.draft_language.text("界面字号", "Interface font size"),
                    &mut state.draft_interface_typography.font_size,
                    10.0,
                    24.0,
                    1.0,
                    " px",
                );

                for (label, value) in [
                    (
                        state
                            .draft_language
                            .text("在新窗口打开书籍", "Open books in a new window"),
                        &mut state.draft_open_books_in_new_window,
                    ),
                    (
                        state
                            .draft_language
                            .text("自动隐藏鼠标", "Auto-hide cursor"),
                        &mut state.draft_auto_hide_cursor,
                    ),
                ] {
                    settings_row_label(ui, label);
                    settings_row_control_sized(ui, SETTINGS_SELECT_WIDTH, |ui| {
                        let toggle = toggle_switch(ui, value);
                        toggle.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Switch,
                                ui.is_enabled(),
                                *value,
                                label,
                            )
                        });
                    });
                    ui.end_row();
                }
            });
    });
}

fn typography_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    state.draft_plugin_settings.fill_layout_image_model();
    reader_layout_settings(ui, state);
    state.schedule_layout_probe();

}

fn reader_layout_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let plugin_settings = &mut state.draft_plugin_settings;
    let model_options = configured_model_options(plugin_settings);
    settings_card(ui, |ui| {
        settings_module_label(ui, language.text("排版模型", "Layout models"));
        ui.add_space(4.0);
        egui::Grid::new("typography-layout-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                semantic_layout_rows(ui, language, plugin_settings, &model_options);
            });
        if !plugin_settings.semantic_layout.model.is_empty() {
            if let Err(error) = plugin_settings.semantic_layout_endpoint() {
                ui.colored_label(palette().muted, error);
            }
        }
    });
}

fn semantic_layout_rows(
    ui: &mut egui::Ui,
    language: AppLanguage,
    plugin_settings: &mut PluginSettings,
    model_options: &[ConfiguredModel],
) {
    use rebook_app_core::plugins::semantic_layout::{LayoutModelProtocol, layout_model_protocol};
    let providers = &plugin_settings.providers;
    let settings = &mut plugin_settings.semantic_layout;
    {
        settings_row_label(
            ui,
            language.text("排版分类模型", "Layout classification model"),
        );
        settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
            configured_model_selector(
                ui,
                "semantic-layout-model",
                model_options,
                &mut settings.provider,
                &mut settings.model,
                language,
            );
            settings_help_icon(ui, language.text(
                "功能说明：补充未被识别的块（脚注、图注等）\n模型选用：用支持图片输入的决策模型或文本模型",
                "Function: Detect missed blocks such as footnotes and captions.\nModel selection: Use a decision model or LLM that accepts images.",
            ));
        });
        ui.end_row();

        let protocol = providers
            .iter()
            .find(|provider| provider.id == settings.provider)
            .map_or(LayoutModelProtocol::Unconfirmed, |provider| {
                layout_model_protocol(provider, &settings.model)
            });
        if protocol != LayoutModelProtocol::Decision {
            settings_row_label(ui, language.text("思考等级", "Reasoning effort"));
            settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                reasoning_effort_selector(
                    ui,
                    "semantic-layout-reasoning-effort",
                    &mut settings.reasoning_effort,
                    model_options.iter().find(|option| {
                        option.provider_id == settings.provider && option.model == settings.model
                    }),
                    language,
                );
            });
            ui.end_row();
        }

        let image_options: Vec<_> = model_options
            .iter()
            .filter(|option| {
                providers
                    .iter()
                    .find(|provider| provider.id == option.provider_id)
                    .is_some_and(|provider| {
                        layout_model_protocol(provider, &option.model)
                            != LayoutModelProtocol::Decision
                    })
            })
            .cloned()
            .collect();
        settings_row_label(ui, language.text("排版生成模型", "Layout generation model"));
        settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
            configured_model_selector(
                ui,
                "image-recognition-model",
                &image_options,
                &mut settings.image_provider,
                &mut settings.image_model,
                language,
            );
            settings_help_icon(ui, language.text(
                "功能说明：公式转latex、公式符号说明、可视化\n模型选用：用支持图片输入的文本模型，思考等级设置不思考",
                "Function: Convert formulas to LaTeX, explain formula symbols, and generate visualizations.\nModel selection: Use an LLM that accepts images and set reasoning effort to None.",
            ));
        });
        ui.end_row();
        settings_row_label(ui, language.text("思考等级", "Reasoning effort"));
        settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
            reasoning_effort_selector(
                ui,
                "image-recognition-reasoning-effort",
                &mut settings.image_reasoning_effort,
                image_options.iter().find(|option| {
                    option.provider_id == settings.image_provider
                        && option.model == settings.image_model
                }),
                language,
            );
        });
        ui.end_row();
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the provider card keeps its dependent connection and model controls together"
)]
fn ai_provider_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let mut remove_provider = None;
    let can_remove_provider = state.draft_plugin_settings.providers.len() > 1;
    for index in 0..state.draft_plugin_settings.providers.len() {
        let provider_id = state.draft_plugin_settings.providers[index].id.clone();
        let fetched_models = state.provider_models_cache.get(&provider_id).cloned();
        let fetch_error = state.provider_models_errors.get(&provider_id).cloned();
        let loading = state.provider_models_loading.as_deref() == Some(&provider_id);
        let mut provider_changed = false;
        let mut refresh_requested = false;
        settings_card(ui, |ui| {
            let provider = &mut state.draft_plugin_settings.providers[index];
            egui::Grid::new(("ai-provider-settings-grid", &provider.id))
                .num_columns(2)
                .spacing([24.0, 16.0])
                .show(ui, |ui| {
                    settings_row_label(ui, language.text("提供商", "Provider"));
                    settings_row_control_sized(ui, 360.0, |ui| {
                        let mut selected_kind = provider.kind;
                        settings_selector(
                            ui,
                            ("ai-provider-kind", &provider.id),
                            SETTINGS_SELECT_WIDTH,
                            ai_provider_kind_label(language, selected_kind),
                            |ui| {
                                for kind in AiProviderKind::ALL {
                                    selector::value(
                                        ui,
                                        &mut selected_kind,
                                        kind,
                                        ai_provider_kind_label(language, kind),
                                    );
                                }
                            },
                        );
                        if can_remove_provider
                            && icon_button(ui, Icon::Trash2)
                                .action_tip(language.text("删除服务", "Remove provider"))
                                .clicked()
                        {
                            remove_provider = Some(index);
                        }
                        if selected_kind != provider.kind {
                            provider.select_kind(selected_kind);
                            provider_changed = true;
                        }
                    });
                    ui.end_row();

                    if provider.kind == AiProviderKind::Custom {
                        settings_row_label(ui, language.text("名称", "Name"));
                        settings_row_control_sized(ui, 324.0, |ui| {
                            text_field_sized(
                                ui,
                                &mut provider.name,
                                false,
                                SETTINGS_MODEL_SELECT_WIDTH,
                            );
                        });
                        ui.end_row();
                    }
                    {
                        settings_row_label(ui, language.text("接口地址", "Base URL"));
                        settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                            if text_field_sized_with_hint(
                                ui,
                                &mut provider.base_url,
                                false,
                                SETTINGS_MODEL_SELECT_WIDTH,
                                "https://api.openai.com/v1",
                            )
                            .changed()
                            {
                                provider_changed = true;
                            }
                        });
                        ui.end_row();
                    }

                    settings_row_label(ui, "API Key");
                    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                        if text_field_sized(
                            ui,
                            &mut provider.api_key,
                            true,
                            SETTINGS_MODEL_SELECT_WIDTH,
                        )
                        .changed()
                        {
                            provider_changed = true;
                        }
                    });
                    ui.end_row();

                    settings_row_label(ui, language.text("模型", "Models"));
                    settings_row_control_sized(ui, 392.0, |ui| {
                        refresh_requested = provider_models_selector(
                            ui,
                            &provider.id,
                            &mut provider.models,
                            fetched_models.as_deref(),
                            loading,
                            fetch_error.as_deref(),
                            language,
                        );
                    });
                    ui.end_row();
                });
        });
        if provider_changed {
            state.invalidate_provider_models(&provider_id);
        }
        let provider = state.draft_plugin_settings.providers[index].clone();
        if refresh_requested && !provider.base_url.trim().is_empty() {
            state.request_provider_models(ProviderModelsRequest {
                provider_id: provider.id,
                kind: provider.kind,
                base_url: provider.base_url,
                api_key: provider.api_key,
            });
        }
        ui.add_space(8.0);
    }
    if let Some(index) = remove_provider {
        if let Some(provider) = state.draft_plugin_settings.providers.get(index) {
            state.provider_models_cache.remove(&provider.id);
            state.provider_models_errors.remove(&provider.id);
            if state.provider_models_loading.as_deref() == Some(&provider.id) {
                state.provider_models_task.cancel();
                state.provider_models_loading = None;
            }
        }
        state.draft_plugin_settings.remove_provider(index);
    }
    if secondary_button(ui, language.text("添加提供商", "Add provider")).clicked() {
        state.draft_plugin_settings.add_provider();
    }
}

fn provider_models_selector(
    ui: &mut egui::Ui,
    provider_id: &str,
    selected_models: &mut Vec<AiModelConfig>,
    fetched_models: Option<&[String]>,
    loading: bool,
    error: Option<&str>,
    language: AppLanguage,
) -> bool {
    let selected_text = match selected_models.as_slice() {
        [] => language.text("请选择模型", "Select models").into(),
        [model] => model.id.clone(),
        models => format!(
            "{} {} {}",
            language.text("已选择", "Selected"),
            models.len(),
            language.text("个模型", "models")
        ),
    };
    settings_selector(
        ui,
        ("ai-provider-models", provider_id),
        SETTINGS_MODEL_SELECT_WIDTH,
        selected_text,
        |ui| {
            let mut options = std::collections::BTreeSet::new();
            if let Some(models) = fetched_models {
                options.extend(models.iter().cloned());
            }
            options.extend(
                selected_models
                    .iter()
                    .map(|model| model.id.trim().to_owned())
                    .filter(|model| !model.is_empty()),
            );
            let mut options: Vec<String> = options.into_iter().collect();
            options.sort_by(|a, b| {
                let sa = selected_models.iter().any(|c| c.id == *a);
                let sb = selected_models.iter().any(|c| c.id == *b);
                sb.cmp(&sa)
                    .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
            });
            if loading {
                ui.horizontal(|ui| {
                    ui.add(crate::ui::LoadingSpinner::new());
                    ui.weak(language.text("正在获取模型…", "Loading models…"));
                });
            } else if let Some(error) = error {
                ui.colored_label(palette().error, error);
            } else if fetched_models.is_some_and(<[String]>::is_empty) {
                ui.weak(language.text("接口未返回可用模型", "The API returned no models"));
            }
            if (loading || error.is_some() || fetched_models.is_some_and(<[String]>::is_empty))
                && !options.is_empty()
            {
                ui.separator();
            }
            for model in options {
                let selected = selected_models
                    .iter()
                    .any(|candidate| candidate.id == model);
                let response = selector::multi_option(ui, &model, selected);
                if response.clicked() {
                    if selected {
                        if selected_models.len() > 1 {
                            selected_models.retain(|candidate| candidate.id != model);
                        }
                    } else {
                        selected_models.push(AiModelConfig::language(model));
                    }
                }
            }
        },
    );
    let refresh_requested = crate::ui::spinning_icon_button(ui, Icon::RefreshCw, loading)
        .action_tip(if loading {
            language.text("正在刷新模型列表…", "Refreshing model list…")
        } else {
            language.text("刷新模型列表", "Refresh model list")
        })
        .clicked()
        && !loading;
    if !loading && let Some(error) = error {
        hint_icon(ui, Icon::AlertCircle, palette().error, error);
    }
    refresh_requested
}

fn ai_chat_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let settings = &mut state.draft_plugin_settings;
    let options = configured_model_options(settings);
    settings_card(ui, |ui| {
        egui::Grid::new("ai-chat-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_row_label(ui, language.text("对话模型", "Chat model"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    configured_model_selector(
                        ui,
                        "chat-model",
                        &options,
                        &mut settings.chat_provider,
                        &mut settings.chat_model,
                        language,
                    );
                    settings_help_icon(
                        ui,
                        language.text("使用能识图的模型", "Use a vision-capable model"),
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("思考等级", "Reasoning effort"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    reasoning_effort_selector(
                        ui,
                        "chat-reasoning-effort",
                        &mut settings.chat_reasoning_effort,
                        options.iter().find(|m| {
                            m.provider_id == settings.chat_provider
                                && m.model == settings.chat_model
                        }),
                        language,
                    );
                });
                ui.end_row();
                let official = settings.prepare_search_selection();
                settings_row_label(
                    ui,
                    language.text("\u{8054}\u{7f51}\u{641c}\u{7d22}", "Web search"),
                );
                settings_row_control_sized(ui, 44.0, |ui| {
                    toggle_switch(ui, &mut settings.web_search.enabled);
                });
                ui.end_row();
                if settings.web_search.enabled {
                    web_search_settings(ui, &mut settings.web_search, official, language);
                }
            });
    });
}

fn web_search_settings(
    ui: &mut egui::Ui,
    settings: &mut crate::plugins::web_search::SearchSettings,
    official: bool,
    language: AppLanguage,
) {
    use crate::plugins::web_search::{SearchKind, SearchMode};
    settings_row_label(
        ui,
        language.text(
            "\u{641c}\u{7d22}\u{63d0}\u{4f9b}\u{5546}",
            "Search provider",
        ),
    );
    let mut selected = if settings.mode == SearchMode::Native {
        None
    } else {
        Some(settings.ensure_service().kind)
    };
    let previous = selected;
    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
        settings_selector(
            ui,
            "web-search-provider",
            SETTINGS_MODEL_SELECT_WIDTH,
            selected.map_or(
                language.text("\u{5b98}\u{65b9}\u{670d}\u{52a1}", "Official service"),
                SearchKind::label,
            ),
            |ui| {
                if official {
                    selector::value(
                        ui,
                        &mut selected,
                        None,
                        language.text("\u{5b98}\u{65b9}\u{670d}\u{52a1}", "Official service"),
                    );
                }
                for kind in SearchKind::ALL {
                    selector::value(ui, &mut selected, Some(kind), kind.label());
                }
            },
        );
    });
    ui.end_row();
    if selected != previous {
        settings.mode = if selected.is_none() {
            SearchMode::Native
        } else {
            SearchMode::External
        };
        if let Some(kind) = selected {
            settings.select_service(kind);
        }
    }
    if settings.mode == SearchMode::Native {
        return;
    }
    let service = settings.ensure_service();
    settings_row_label(
        ui,
        language.text("\u{63a5}\u{53e3}\u{5730}\u{5740}", "Endpoint"),
    );
    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
        ui.push_id((&service.id, "endpoint"), |ui| {
            text_field_sized(
                ui,
                &mut service.endpoint,
                false,
                SETTINGS_MODEL_SELECT_WIDTH,
            );
        });
    });
    ui.end_row();
    settings_row_label(ui, "API Key");
    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
        ui.push_id((&service.id, "api-key"), |ui| {
            text_field_sized(ui, &mut service.api_key, true, SETTINGS_MODEL_SELECT_WIDTH);
        });
    });
    ui.end_row();
}

fn ocr_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let settings = &mut state.draft_plugin_settings;
    let options = configured_model_options(settings);
    settings_card(ui, |ui| {
        egui::Grid::new("metadata-ocr-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_module_row_label(ui, language.text("元数据识别", "Metadata recognition"));
                settings_row_control_sized(ui, 260.0, |ui| {
                    toggle_switch(ui, &mut settings.ocr_enabled);
                    field_label(
                        ui,
                        language.text(
                            "识别目录、作者、书名",
                            "Recognize contents, author, and title",
                        ),
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("识别模型", "Recognition model"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    configured_model_selector(
                        ui,
                        "ocr-model",
                        &options,
                        &mut settings.ocr_provider,
                        &mut settings.ocr_model,
                        language,
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("思考等级", "Reasoning effort"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    reasoning_effort_selector(
                        ui,
                        "ocr-reasoning-effort",
                        &mut settings.ocr_reasoning_effort,
                        options.iter().find(|m| {
                            m.provider_id == settings.ocr_provider && m.model == settings.ocr_model
                        }),
                        language,
                    );
                });
                ui.end_row();
            });
    });
    ui.add_space(12.0);
    settings_card(ui, |ui| {
        egui::Grid::new("pdf-ocr-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_module_row_label(ui, language.text("正文识别", "Document recognition"));
                settings_row_control_sized(ui, 44.0, |ui| {
                    toggle_switch(ui, &mut settings.pdf_ocr_enabled);
                });
                ui.end_row();

                settings_row_label(ui, language.text("提供商", "Provider"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    settings_selector(
                        ui,
                        "pdf-ocr-provider",
                        SETTINGS_MODEL_SELECT_WIDTH,
                        settings.pdf_ocr_provider.label(),
                        |ui| {
                            for provider in PdfOcrProviderKind::ALL {
                                selector::value(
                                    ui,
                                    &mut settings.pdf_ocr_provider,
                                    provider,
                                    provider.label(),
                                );
                            }
                        },
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("识别模型", "Recognition model"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    match settings.pdf_ocr_provider {
                        PdfOcrProviderKind::PaddleOcr => {
                            settings_selector(
                                ui,
                                "paddle-ocr-model",
                                SETTINGS_MODEL_SELECT_WIDTH,
                                settings.paddle_ocr_model.clone(),
                                |ui| {
                                    for model in [
                                        "PaddleOCR-VL-1.6",
                                        "PaddleOCR-VL-1.5",
                                        "PaddleOCR-VL",
                                        "PP-StructureV3",
                                    ] {
                                        selector::value(
                                            ui,
                                            &mut settings.paddle_ocr_model,
                                            model.to_owned(),
                                            model,
                                        );
                                    }
                                },
                            );
                        }
                        PdfOcrProviderKind::MinerU => {
                            settings_selector(
                                ui,
                                "mineru-ocr-model",
                                SETTINGS_MODEL_SELECT_WIDTH,
                                settings.mineru_model.clone(),
                                |ui| {
                                    selector::value(
                                        ui,
                                        &mut settings.mineru_model,
                                        "vlm".into(),
                                        "VLM",
                                    );
                                    selector::value(
                                        ui,
                                        &mut settings.mineru_model,
                                        "pipeline".into(),
                                        "Pipeline",
                                    );
                                },
                            );
                        }
                    }
                });
                ui.end_row();

                settings_row_label(
                    ui,
                    match settings.pdf_ocr_provider {
                        PdfOcrProviderKind::PaddleOcr => "Access Token",
                        PdfOcrProviderKind::MinerU => "API Token",
                    },
                );
                settings_row_control_sized(ui, 324.0, |ui| {
                    match settings.pdf_ocr_provider {
                        PdfOcrProviderKind::PaddleOcr => text_field_sized(
                            ui,
                            &mut settings.paddle_ocr_token,
                            true,
                            SETTINGS_MODEL_SELECT_WIDTH,
                        ),
                        PdfOcrProviderKind::MinerU => text_field_sized(
                            ui,
                            &mut settings.mineru_token,
                            true,
                            SETTINGS_MODEL_SELECT_WIDTH,
                        ),
                    };
                    provider_credential_button(
                        ui,
                        settings.pdf_ocr_provider.credential_url(),
                        language.text("访问提供商官网获取", "Visit the provider website"),
                    );
                });
                ui.end_row();
            });
    });
}

fn translation_settings(ui: &mut egui::Ui, state: &mut SettingsFeature) {
    let language = state.draft_language;
    let settings = &mut state.draft_plugin_settings;
    let options = configured_model_options(settings);
    settings_card(ui, |ui| {
        egui::Grid::new("translation-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_row_label(ui, language.text("翻译模型", "Translation model"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    configured_model_selector(
                        ui,
                        "translation-model",
                        &options,
                        &mut settings.translation_provider,
                        &mut settings.translation_model,
                        language,
                    );
                    settings_help_icon(ui, language.text(
                        "使用文字能力强、速度快模型（gemini的flash系列）\n思考等级设置“低”或“不思考”",
                        "Use a fast model with strong language capabilities (Gemini Flash series)\nSet reasoning effort to “Low” or “None”",
                    ));
                });
                ui.end_row();

                settings_row_label(ui, language.text("思考等级", "Reasoning effort"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    reasoning_effort_selector(
                        ui,
                        "translation-reasoning-effort",
                        &mut settings.translation_reasoning_effort,
                        options.iter().find(|m| {
                            m.provider_id == settings.translation_provider
                                && m.model == settings.translation_model
                        }),
                        language,
                    );
                });
                ui.end_row();

                let target=&mut settings.target_language;
                let languages = rebook_app_core::preferences::LANGUAGES.map(AppLanguage::code);
                let custom=state.custom_target || (target!=TARGET_LANGUAGE_SYSTEM && !languages.contains(&target.as_str()));
                let custom_label=language.text("自定义语言","Custom language");
                settings_row_label(ui, language.text("翻译为", "Translate to"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    let label=if custom {custom_label.to_owned()} else {target_language_label(target,language)};
                    settings_selector(ui,"translation-target",SETTINGS_MODEL_SELECT_WIDTH,label,|ui|{
                        for value in std::iter::once(TARGET_LANGUAGE_SYSTEM).chain(languages){
                            if selector::option(ui,&target_language_label(value,language),!custom && target==value).clicked(){
                                *target=value.into();
                                state.custom_target=false;
                            }
                        }
                        if selector::option(ui,custom_label,custom).clicked() && !custom{
                            state.custom_target=true;
                            target.clear();
                        }
                    });
                });
                ui.end_row();
                if custom {
                    settings_row_label(ui,custom_label);
                    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                        text_field_sized_with_hint(ui,target,false,SETTINGS_MODEL_SELECT_WIDTH,language.text("输入语言","Enter a language"));
                    });
                    ui.end_row();
                }

                settings_row_label(ui, language.text("提取术语", "Extract terms"));
                settings_row_control_sized(ui, 44.0, |ui| {
                    toggle_switch(ui, &mut settings.expert_translation).action_tip(language.text(
                        "自动积累本书的专业术语译法，用于后续翻译，保持术语一致。已有译文不会自动重译。",
                        "Remember this book's terminology for consistent future translations. Existing translations are kept.",
                    ));
                });
                ui.end_row();

                settings_row_label(ui, language.text("显示原文", "Show original text"));
                settings_row_control_sized(ui, 44.0, |ui| {
                    let mut show_original = settings.translation_mode == TranslationMode::Bilingual;
                    if toggle_switch(ui, &mut show_original).changed() {
                        settings.translation_mode = if show_original {
                            TranslationMode::Bilingual
                        } else {
                            TranslationMode::Replace
                        };
                    }
                });
                ui.end_row();
            });
    });
}

fn reasoning_effort_label(language: AppLanguage, effort: ReasoningEffort) -> &'static str {
    let chinese = match effort {
        ReasoningEffort::Default => "默认",
        ReasoningEffort::None => "不思考",
        ReasoningEffort::Minimal => "极低",
        ReasoningEffort::Low => "低",
        ReasoningEffort::Medium => "中",
        ReasoningEffort::High => "高",
        ReasoningEffort::Max => "最高",
    };
    language.text(chinese, effort.label())
}

fn reasoning_effort_selector(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    selected: &mut ReasoningEffort,
    model: Option<&ConfiguredModel>,
    language: AppLanguage,
) {
    let levels = model.map_or(&ReasoningEffort::ALL[..], |m| {
        crate::plugins::llm::reasoning_levels(m.kind, &m.model)
    });
    if !levels.contains(selected) {
        *selected = ReasoningEffort::Default;
    }
    settings_selector(
        ui,
        id_salt,
        SETTINGS_MODEL_SELECT_WIDTH,
        reasoning_effort_label(language, *selected),
        |ui| {
            for &effort in levels {
                selector::value(
                    ui,
                    selected,
                    effort,
                    reasoning_effort_label(language, effort),
                );
            }
        },
    );
}

fn configured_model_options(settings: &PluginSettings) -> Vec<ConfiguredModel> {
    let mut options = Vec::new();
    for (index, provider) in settings.providers.iter().enumerate() {
        let provider_name = if provider.name.trim().is_empty() {
            format!("Provider {}", index + 1)
        } else {
            provider.name.trim().to_owned()
        };
        for model in &provider.models {
            let id = model.id.trim();
            if !id.is_empty() {
                options.push(ConfiguredModel {
                    provider_id: provider.id.clone(),
                    provider_name: provider_name.clone(),
                    kind: provider.kind,
                    model: id.to_owned(),
                });
            }
        }
    }
    options
}

fn configure_settings_scrollbar(ui: &mut egui::Ui) {
    let scroll = &mut ui.style_mut().spacing.scroll;
    scroll.floating = true;
    scroll.floating_allocated_width = 0.0;
    scroll.floating_width = 3.0;
    scroll.bar_width = 7.0;
    scroll.bar_inner_margin = 4.0;
    scroll.bar_outer_margin = 0.0;
    scroll.foreground_color = false;
    scroll.dormant_background_opacity = 0.0;
    scroll.active_background_opacity = 0.08;
    scroll.interact_background_opacity = 0.16;
    scroll.dormant_handle_opacity = 0.28;
    scroll.active_handle_opacity = 0.45;
    scroll.interact_handle_opacity = 0.68;
}

fn configured_model_selector(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    options: &[ConfiguredModel],
    selected_provider: &mut String,
    selected_model: &mut String,
    language: AppLanguage,
) {
    let selected_text = options
        .iter()
        .find(|option| option.provider_id == *selected_provider && option.model == *selected_model)
        .map_or_else(
            || language.text("请选择模型", "Select a model").into(),
            |option| format!("{} / {}", option.provider_name, option.model),
        );
    settings_selector(
        ui,
        id_salt,
        SETTINGS_MODEL_SELECT_WIDTH,
        selected_text,
        |ui| {
            if options.is_empty() {
                ui.weak(language.text(
                    "请先在 AI 提供商中添加模型",
                    "Add a model under AI providers first",
                ));
            }
            for option in options {
                let selected =
                    option.provider_id == *selected_provider && option.model == *selected_model;
                let label = format!("{} / {}", option.provider_name, option.model);
                if selector::option(ui, &label, selected).clicked() {
                    selected_provider.clone_from(&option.provider_id);
                    selected_model.clone_from(&option.model);
                }
            }
        },
    );
}

fn font_family_selector(
    ui: &mut egui::Ui,
    id_salt: &'static str,
    selected: &mut String,
    font_families: &[String],
    language: Option<AppLanguage>,
) {
    let selected_text =
        crate::fonts::family_label(ui.ctx(), &font_family_label(selected, language));
    let button = ui
        .push_id(id_salt, |ui| {
            selector::button(
                ui,
                &selected_text,
                &selected_text,
                Some(SETTINGS_FONT_SELECT_WIDTH),
            )
        })
        .inner;
    let opening = button.clicked();
    selector::menu(&button, SETTINGS_FONT_SELECT_WIDTH, |ui| {
        let height = selector::option_height(ui);
        let mut scroll = egui::ScrollArea::vertical()
            .max_height(280.)
            .auto_shrink([false, true]);
        if opening && let Some(index) = font_families.iter().position(|name| name == selected) {
            scroll = scroll.vertical_scroll_offset(((index as f32 + 0.5) * height - 140.).max(0.));
        }
        scroll.show_rows(ui, height, font_families.len(), |ui, range| {
            for family in &font_families[range] {
                let name =
                    crate::fonts::family_label(ui.ctx(), &font_family_label(family, language));
                if selector::option(ui, &name, *selected == *family).clicked() {
                    selected.clone_from(family);
                    crate::fonts::request_family(ui.ctx(), family);
                }
            }
        });
    });
}

fn font_family_label(family: &str, language: Option<AppLanguage>) -> String {
    if family == SYSTEM_INTERFACE_FONT
        && language.is_some_and(|language| language.resolved() == AppLanguage::SimplifiedChinese)
    {
        "跟随系统".into()
    } else {
        family.into()
    }
}

pub(super) fn secondary_button(ui: &mut egui::Ui, text: &str) -> Response {
    crate::ui::settings_action_button(ui, text, false, None)
}

fn secondary_button_sized(ui: &mut egui::Ui, text: &str, width: f32) -> Response {
    crate::ui::settings_action_button(ui, text, false, Some(Vec2::new(width, 32.0)))
}

pub(crate) fn toggle_switch(ui: &mut egui::Ui, value: &mut bool) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(42.0, 24.0), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let progress = ui.ctx().animate_bool_with_time(response.id, *value, 0.14);
    if ui.is_rect_visible(rect) {
        // Disabled widgets already inherit egui's reduced opacity.
        let track = if *value {
            palette().control_active
        } else if !ui.is_enabled() || response.hovered() {
            palette().hovered_stroke
        } else {
            palette().border
        };
        ui.painter().rect_filled(rect, rect.height() / 2.0, track);
        let knob_radius = 9.0;
        let knob_x = egui::lerp(
            (rect.left() + 3.0 + knob_radius)..=(rect.right() - 3.0 - knob_radius),
            progress,
        );
        ui.painter().circle_filled(
            egui::pos2(knob_x, rect.center().y),
            knob_radius,
            Color32::WHITE,
        );
    }
    response
}

fn cloud_settings(ui: &mut egui::Ui, state: &mut SettingsFeature, sync_status: &SyncButtonState) {
    let language = state.draft_language;
    let settings = &mut state.draft_sync_settings;
    settings_card(ui, |ui| {
        egui::Grid::new("cloud-settings-grid")
            .num_columns(2)
            .spacing([24.0, 16.0])
            .show(ui, |ui| {
                settings_module_row_label(ui, language.text("WebDAV 同步", "WebDAV sync"));
                settings_row_control_sized(ui, 44.0, |ui| {
                    toggle_switch(ui, &mut settings.enabled);
                });
                ui.end_row();

                settings_row_label(ui, language.text("提供商", "Provider"));
                settings_row_control_sized(ui, 324.0, |ui| {
                    let mut selected_provider = settings.provider;
                    settings_selector(
                        ui,
                        "cloud-provider",
                        SETTINGS_MODEL_SELECT_WIDTH,
                        cloud_provider_kind_label(language, selected_provider),
                        |ui| {
                            for provider in CloudProviderKind::ALL {
                                selector::value(
                                    ui,
                                    &mut selected_provider,
                                    provider,
                                    cloud_provider_kind_label(language, provider),
                                );
                            }
                        },
                    );
                    provider_credential_button(
                        ui,
                        selected_provider.credential_url(),
                        language.text("访问帮助文档", "Open help documentation"),
                    );
                    if selected_provider != settings.provider {
                        settings.select_provider(selected_provider);
                    }
                });
                ui.end_row();

                if settings.provider == CloudProviderKind::Custom {
                    settings_row_label(ui, language.text("接口地址", "Base URL"));
                    settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                        text_field_sized(
                            ui,
                            &mut settings.base_url,
                            false,
                            SETTINGS_MODEL_SELECT_WIDTH,
                        );
                    });
                    ui.end_row();
                }

                settings_row_label(ui, language.text("用户名", "Username"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    text_field_sized(
                        ui,
                        &mut settings.username,
                        false,
                        SETTINGS_MODEL_SELECT_WIDTH,
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("密码", "Password"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    text_field_sized(
                        ui,
                        &mut state.draft_sync_password,
                        true,
                        SETTINGS_MODEL_SELECT_WIDTH,
                    );
                });
                ui.end_row();

                settings_row_label(ui, language.text("设备名称", "Device name"));
                settings_row_control_sized(ui, SETTINGS_MODEL_SELECT_WIDTH, |ui| {
                    text_field_sized(
                        ui,
                        &mut settings.device_name,
                        false,
                        SETTINGS_MODEL_SELECT_WIDTH,
                    );
                });
                ui.end_row();
            });
    });
    ui.add_space(12.0);
    let applied_sync = &state.applied.sync_settings;
    let colors = palette();
    let (text, color) = if !applied_sync.enabled {
        (language.text("未开启", "Disabled").into(), colors.muted)
    } else if applied_sync.base_url.trim().is_empty() {
        (
            language
                .text("待配置服务器", "Server not configured")
                .into(),
            colors.muted,
        )
    } else {
        sync_status.request_status_repaint(ui.ctx());
        match sync_status {
            SyncButtonState::Idle => (
                language.text("等待同步", "Waiting to sync").into(),
                colors.muted,
            ),
            SyncButtonState::Failed { .. } => (sync_status.hover_text(language), colors.error_text),
            _ => (sync_status.hover_text(language), colors.accent_text),
        }
    };
    settings_card(ui, |ui| {
        settings_module_label(ui, language.text("同步状态", "Sync status"));
        ui.label(
            RichText::new(text)
                .size(crate::ui::scaled_font_size(13.0))
                .color(color),
        );
    });
}

fn provider_credential_button(ui: &mut egui::Ui, url: &str, tooltip: &str) {
    if small_icon_button(ui, Icon::ExternalLink)
        .action_tip(tooltip)
        .clicked()
    {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

fn target_language_label(value: &str, language: AppLanguage) -> String {
    if value == TARGET_LANGUAGE_SYSTEM {
        return language.text("跟随系统", "Follow system").into();
    }
    rebook_app_core::preferences::LANGUAGES
        .into_iter()
        .find(|l| l.code() == value)
        .map(|l| l.name())
        .unwrap_or(value)
        .to_owned()
}

fn ai_provider_kind_label(language: AppLanguage, kind: AiProviderKind) -> &'static str {
    if kind == AiProviderKind::Custom {
        language.text("自定义", "Custom")
    } else {
        kind.label()
    }
}

fn cloud_provider_kind_label(language: AppLanguage, kind: CloudProviderKind) -> &'static str {
    match kind {
        CloudProviderKind::CstCloud => match language.resolved() {
            AppLanguage::SimplifiedChinese => "中国科技云",
            AppLanguage::TraditionalChinese => "中國科技雲",
            _ => kind.label(),
        },
        CloudProviderKind::Custom => language.text("自定义", "Custom"),
        _ => kind.label(),
    }
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(crate::ui::scaled_font_size(12.0))
            .color(palette().muted),
    );
}

fn settings_module_label(ui: &mut egui::Ui, text: &str) {
    let color = palette().text;
    let font = crate::ui::InterfaceWeight::Bold.font(ui.ctx(), crate::ui::scaled_font_size(14.0));
    let galley = ui.painter().layout_no_wrap(text.into(), font, color);
    let desired_size = Vec2::new(galley.mesh_bounds.width(), galley.size().y);
    let (rect, _) = ui.allocate_exact_size(desired_size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let origin = egui::pos2(
            rect.left() - galley.mesh_bounds.min.x,
            rect.center().y - galley.mesh_bounds.center().y,
        );
        ui.painter().galley(origin, galley, color);
    }
}

fn settings_module_row_label(ui: &mut egui::Ui, text: &str) {
    settings_row_control(ui, |ui| settings_module_label(ui, text));
}

fn settings_row_label(ui: &mut egui::Ui, text: &str) {
    settings_row_label_sized(ui, text, 0.0, 32.0);
}

fn settings_label_galley(ui: &egui::Ui, text: &str) -> std::sync::Arc<egui::Galley> {
    let color = palette().muted;
    let font = egui::FontId::proportional(crate::ui::scaled_font_size(12.0));
    ui.painter().layout_no_wrap(text.into(), font, color)
}

fn settings_row_label_sized(ui: &mut egui::Ui, text: &str, width: f32, height: f32) {
    let galley = settings_label_galley(ui, text);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(galley.size().x.max(width), height),
        egui::Sense::hover(),
    );
    if ui.is_rect_visible(rect) {
        let origin = egui::pos2(
            rect.left(),
            rect.center().y - galley.mesh_bounds.center().y,
        );
        ui.painter().galley(origin, galley, palette().muted);
    }
}

fn settings_help_icon(ui: &mut egui::Ui, text: &str) {
    hint_icon(ui, Icon::CircleHelp, palette().muted, text);
}

fn settings_choice_row(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    settings_row_control(ui, |ui| {
        ui.spacing_mut().item_spacing.x = crate::ui::CHOICE_GAP;
        content(ui);
    });
}

fn settings_row_control(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    settings_row_control_sized(ui, 0.0, content);
}

fn settings_row_control_sized(ui: &mut egui::Ui, width: f32, content: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 32.0),
        egui::Layout::left_to_right(egui::Align::Center),
        content,
    );
}

fn font_family_row(
    ui: &mut egui::Ui,
    label: &str,
    id_salt: &'static str,
    selected: &mut String,
    font_families: &[String],
    language: Option<AppLanguage>,
) {
    settings_row_label(ui, label);
    settings_row_control_sized(ui, SETTINGS_FONT_SELECT_WIDTH, |ui| {
        font_family_selector(ui, id_salt, selected, font_families, language);
    });
    ui.end_row();
}

fn settings_slider_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    minimum: f32,
    maximum: f32,
    step: f32,
    suffix: &str,
) {
    settings_row_label(ui, label);
    settings_row_control_sized(ui, 250.0, |ui| {
        let (response, next) = smooth_numeric_slider(ui, *value, minimum, maximum, step, suffix);
        if response.changed() {
            *value = next;
        }
    });
    ui.end_row();
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn settings_u16_slider_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut u16,
    minimum: u16,
    maximum: u16,
    step: u16,
) {
    settings_row_label(ui, label);
    settings_row_control_sized(ui, 250.0, |ui| {
        let (response, next) = smooth_numeric_slider(
            ui,
            f32::from(*value),
            f32::from(minimum),
            f32::from(maximum),
            f32::from(step),
            "",
        );
        if response.changed() {
            *value = next.round() as u16;
        }
    });
    ui.end_row();
}

pub(crate) fn smooth_numeric_slider(
    ui: &mut egui::Ui,
    value: f32,
    minimum: f32,
    maximum: f32,
    step: f32,
    suffix: &str,
) -> (Response, f32) {
    let desired_size = Vec2::new(250.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click_and_drag());
    let value_width = 48.0;
    let track_rect = egui::Rect::from_center_size(
        egui::pos2(
            rect.left() + (rect.width() - value_width) / 2.0,
            rect.center().y,
        ),
        Vec2::new(rect.width() - value_width - 8.0, 6.0),
    );
    let span = (maximum - minimum).max(f32::EPSILON);
    let mut next = value.clamp(minimum, maximum);
    if (response.dragged() || response.clicked())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let normalized = ((pointer.x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0);
        let raw = minimum + normalized * span;
        next = ((raw - minimum) / step).round() * step + minimum;
        next = next.clamp(minimum, maximum);
        if (next - value).abs() > f32::EPSILON {
            response.mark_changed();
        }
    }

    let normalized = (next - minimum) / span;
    let thumb_x = egui::lerp(track_rect.left()..=track_rect.right(), normalized);
    let filled_rect = egui::Rect::from_min_max(
        track_rect.min,
        egui::pos2(thumb_x.max(track_rect.left() + 3.0), track_rect.bottom()),
    );
    let thumb_rect = egui::Rect::from_center_size(
        egui::pos2(thumb_x, track_rect.center().y),
        Vec2::new(4.0, 18.0),
    );
    ui.painter()
        .rect_filled(track_rect, 3.0, palette().surface_muted);
    ui.painter()
        .rect_filled(filled_rect, 3.0, palette().accent_soft);
    ui.painter().rect_filled(thumb_rect, 2.0, palette().control_active);
    ui.painter().text(
        egui::pos2(rect.right(), rect.center().y),
        egui::Align2::RIGHT_CENTER,
        if step < 1.0 {
            format!("{next:.1}{suffix}")
        } else {
            format!("{next:.0}{suffix}")
        },
        egui::TextStyle::Body.resolve(ui.style()),
        palette().text,
    );
    response = response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    (response, next)
}

fn settings_card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(palette().card_fill)
        .stroke(egui::Stroke::new(1.0, palette().border))
        .corner_radius(9)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width((width - 28.0).max(1.0));
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            content(ui);
        });
}

fn text_field_sized(ui: &mut egui::Ui, value: &mut String, password: bool, width: f32) -> Response {
    text_field_sized_with_hint(ui, value, password, width, "")
}

fn text_field_sized_with_hint(
    ui: &mut egui::Ui,
    value: &mut String,
    password: bool,
    width: f32,
    hint: &str,
) -> Response {
    crate::ui::singleline_field(
        ui,
        width,
        egui::TextEdit::singleline(value).hint_text(hint).password(password),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_fixture() -> SettingsFeature {
        let preferences = crate::preferences::ReaderPreferences::default();
        let mut sync_settings = crate::sync::SyncSettings::new_device();
        sync_settings.enabled = true;
        sync_settings.base_url = "https://example.test/dav".into();
        let applied = crate::settings::AppliedSettings {
            spread: preferences.spread,
            reading_mode: preferences.reading_mode,
            focus_style: preferences.focus_style,
            open_books_in_new_window: preferences.open_books_in_new_window,
            hide_cursor_in_focus_mode: preferences.hide_cursor_in_focus_mode,
            interface_typography: preferences.interface_typography,
            typography: preferences.typography,
            typesetting: preferences.typesetting,
            plugin_settings: crate::plugins::PluginSettings::default(),
            language: AppLanguage::English,
            theme: crate::preferences::AppTheme::Light,
            reader_theme: preferences.reader_theme,
            selection_granularity: preferences.selection_granularity,
            shortcuts: preferences.shortcuts,
            sync_settings,
            sync_password: String::new(),
        };
        SettingsFeature::from_applied(applied)
    }

    #[test]
    fn new_window_switch_is_opt_in_after_interface_size() {
        let mut state = settings_fixture();
        state.open();
        assert!(!state.draft_settings().open_books_in_new_window);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |state: &mut SettingsFeature, events| {
            let mut output = ctx.run_ui(
                egui::RawInput { events, ..Default::default() },
                |ui| system_settings(ui, state),
            );
            output.textures_delta.clear();
            output
        };
        let _ = frame(&mut state, vec![]);
        let output = frame(&mut state, vec![]);
        let labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect::<Vec<_>>();
        let row = |name| labels.iter().position(|text| *text == name).unwrap();
        let label = "Open books in a new window";
        assert!(row("Interface font size") < row(label) && row(label) < row("Auto-hide cursor"));
        let rect = output.platform_output.accesskit_update.unwrap().nodes.into_iter()
            .find(|(_, n)| n.role() == egui::Role::Switch && n.label() == Some(label))
            .and_then(|(_, n)| n.bounds()).unwrap();
        let pos = egui::pos2(((rect.x0 + rect.x1) / 2.) as f32, ((rect.y0 + rect.y1) / 2.) as f32);
        let _ = frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let _ = frame(&mut state, vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert!(state.draft_settings().open_books_in_new_window);
        assert!(!state.applied.open_books_in_new_window);
    }

    #[test]
    fn new_window_shortcuts_are_first_in_system_and_mouse_input_can_be_rebound() {
        use crate::preferences::BookMouseShortcut::{MiddleClick, ShiftClick};
        let mut state = settings_fixture();
        state.open();
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(Default::default(), |ui| shortcut_settings(ui, &mut state));
        output.textures_delta.clear();
        let labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect::<Vec<_>>();
        let system = labels.iter().rposition(|s| *s == "System").unwrap();
        assert_eq!(&labels[system + 1..system + 4], &["Open book in new window", "Shift + Left click", "Middle click"]);
        let action = ShortcutAction::OpenBookNewWindow;
        action.remove_binding(&mut state.draft_shortcuts, 1);
        assert_eq!(action.mouse_bindings(&state.draft_shortcuts), &[ShiftClick]);
        state.capturing_shortcut = Some(ShortcutCaptureTarget { action, slot: None });
        let event = egui::Event::PointerButton {
            pos: egui::Pos2::ZERO, button: egui::PointerButton::Middle,
            pressed: false, modifiers: egui::Modifiers::NONE,
        };
        let mut captured = ctx.run_ui(egui::RawInput { events: vec![event], ..Default::default() },
            |ui| capture_shortcut_input(ui, &mut state));
        captured.textures_delta.clear();
        assert!(state.capturing_shortcut.is_none());
        assert_eq!(action.mouse_bindings(&state.draft_shortcuts), &[ShiftClick, MiddleClick]);
    }

    #[test]
    fn auto_hide_cursor_is_the_last_system_setting() {
        let mut state = settings_fixture();
        state.open();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |state: &mut SettingsFeature, events| {
            let mut output = ctx.run_ui(
                egui::RawInput { events, ..Default::default() },
                |ui| system_settings(ui, state),
            );
            output.textures_delta.clear();
            output
        };
        frame(&mut state, vec![]);
        let output = frame(&mut state, vec![]);
        let last_label = output.shapes.iter().rev().find_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        });
        assert_eq!(last_label, Some("Auto-hide cursor"));
        let bounds = output
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .into_iter()
            .find(|(_, n)| n.role() == egui::Role::Switch && n.label() == last_label)
            .and_then(|(_, n)| n.bounds())
            .expect("system cursor switch");
        let pos = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.) as f32,
            ((bounds.y0 + bounds.y1) / 2.) as f32,
        );
        frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_ne!(
            state.draft_settings().hide_cursor_in_focus_mode,
            state.applied.hide_cursor_in_focus_mode,
        );
    }

    #[test]
    fn settings_tabs_stop_requesting_frames_when_idle() {
        let sync_status = SyncButtonState::Running {
            stage: crate::sync::SyncStage::Books,
            completed: 2,
            total: 5,
            ready_books: (2, 5),
        };
        let mut state = settings_fixture();
        state.open = true;
        for tab in [
            SettingsTab::System,
            SettingsTab::Typography,
            SettingsTab::Shortcuts,
            SettingsTab::Ai,
            SettingsTab::AiChat,
            SettingsTab::Translation,
            SettingsTab::Ocr,
            SettingsTab::Cloud,
            SettingsTab::About,
        ] {
            state.settings_tab = tab;
            state.draft_focus_style = crate::preferences::FocusStyle::SurroundingDim;
            let ctx = egui::Context::default();
            for pass in 0..12 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            Vec2::new(1000.0, 800.0),
                        )),
                        time: Some(f64::from(pass) * 0.2),
                        ..Default::default()
                    },
                    |_| settings_overlay(&ctx, &mut state, &sync_status),
                );
                let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                output.textures_delta.clear();
                if pass == 11 {
                    assert_eq!(delay, std::time::Duration::MAX, "tab={tab:?}");
                    if tab == SettingsTab::Cloud {
                        let text_position = |label: &str| {
                            output.shapes.iter().find_map(|clipped| match &clipped.shape {
                                egui::Shape::Text(text) if text.galley.text().contains(label) => {
                                    Some(text.pos.y)
                                }
                                _ => None,
                            })
                        };
                        let provider = text_position("Provider").expect("provider field");
                        let status = text_position("Sync status").expect("sync status heading");
                        let progress = text_position("2/5 books ready").expect("live sync progress");
                        assert!(provider < status && status < progress);
                        assert!(text_position(" · https://example.test/dav").is_none());
                    }
                }
            }
        }

        let ctx = egui::Context::default();
        state.draft_shortcuts.shelf_forward.0.push(egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::F10,
        ));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            shortcut_group(
                ui,
                &mut state,
                "test-navigation-shortcuts",
                "System",
                &[(ShortcutAction::ReturnToShelf, "Back"), (ShortcutAction::ShelfForward, "Forward")],
            );
        });
        output.textures_delta.clear();
        let button_centers: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect)
                if (rect.rect.width() - SHORTCUT_CONTROL_WIDTH).abs() < 0.1
                    && (rect.rect.height() - SHORTCUT_CONTROL_HEIGHT).abs() < 0.1 =>
            {
                Some(rect.rect.center().y)
            }
            _ => None,
        }).collect();
        assert_eq!(button_centers.len(), 3);
        for (label, expected_y) in [("Back", button_centers[0]), ("Forward", button_centers[1])] {
            let label_y = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos.y + text.galley.mesh_bounds.center().y)
                }
                _ => None,
            }).expect("shortcut row label");
            assert!((label_y - expected_y).abs() < 0.5, "{label} is centered against its buttons");
        }
        assert!((button_centers[1] - button_centers[2]).abs() < 0.5);
    }

    #[test]
    fn choice_selection_uses_neutral_fill_and_stronger_text_without_an_outline() {
        let ctx = egui::Context::default();
        let mut buttons = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for selected in [false, true] {
                let theme = choice_icon_button(ui, Icon::Sun, "Light", selected);
                let mode = crate::ui::choice_button(ui, "Classic", selected);
                let period = crate::ui::choice_button(ui, "Week", selected);
                buttons.push((theme.rect, "Light", selected));
                buttons.push((mode.rect, "Classic", selected));
                buttons.push((period.rect, "Week", selected));
            }
        });
        output.textures_delta.clear();
        for (bounds, label, selected) in buttons {
            let frame = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(frame) if frame.rect == bounds => Some(frame),
                    _ => None,
                })
                .expect("choice frame");
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text)
                        if text.galley.text() == label
                            && bounds.contains(text.pos + text.galley.size() * 0.5) =>
                    {
                        Some(
                            text.override_text_color
                                .unwrap_or(text.galley.job.sections[0].format.color),
                        )
                    }
                    _ => None,
                })
                .expect("choice label");
            let p = palette();
            assert_eq!(text, if selected { p.text } else { p.muted });
            let highlight = if p.dark {
                Color32::from_white_alpha(20)
            } else {
                Color32::from_black_alpha(13)
            };
            assert_eq!(
                frame.fill,
                if selected {
                    highlight
                } else {
                    Color32::TRANSPARENT
                }
            );
            assert_eq!(frame.stroke, egui::Stroke::NONE);
            assert_eq!(frame.corner_radius, egui::CornerRadius::same(8));
        }
    }

    #[test]
    fn hovering_an_inactive_choice_keeps_its_label_muted() {
        let ctx = egui::Context::default();
        let mut bounds = egui::Rect::NOTHING;
        for hover in [false, true] {
            let mut input = egui::RawInput::default();
            if hover {
                input
                    .events
                    .push(egui::Event::PointerMoved(bounds.center()));
            }
            let mut output = ctx.run_ui(input, |ui| {
                let response = crate::ui::choice_button(ui, "Light", false);
                assert_eq!(response.hovered(), hover);
                bounds = response.rect;
            });
            output.textures_delta.clear();
            if hover {
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Rect(frame) if frame.rect == bounds
                        && frame.fill != Color32::TRANSPARENT
                        && frame.stroke == egui::Stroke::NONE
                )));
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == "Light"
                        && text.galley.job.sections[0].format.color == palette().muted
                )));
            }
        }
    }

    #[test]
    fn secondary_buttons_keep_dynamic_and_fixed_widths_separate() {
        egui::__run_test_ui(|ui| {
            let dynamic = secondary_button(ui, "Restore defaults");
            let fixed = secondary_button_sized(ui, "Check", 72.0);

            assert!(dynamic.rect.width() > 0.0);
            assert!((dynamic.rect.height() - 32.0).abs() < 0.01);
            assert!((fixed.rect.width() - 72.0).abs() < 0.01);
            assert!((fixed.rect.height() - 32.0).abs() < 0.01);
        });
    }

    #[test]
    fn toggle_switch_uses_compact_pill_geometry() {
        egui::__run_test_ui(|ui| {
            let mut enabled = false;
            let response = toggle_switch(ui, &mut enabled);
            assert!((response.rect.width() - 42.0).abs() < 0.01);
            assert!((response.rect.height() - 24.0).abs() < 0.01);
            assert!(!enabled);
        });
    }

    fn selector_frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        mut draw: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(800., 600.),
                )),
                events,
                ..Default::default()
            },
            |ui| draw(ui),
        );
        output.textures_delta.clear();
        output
    }

    fn click_label(
        ctx: &egui::Context,
        label: &str,
        mut draw: impl FnMut(&mut egui::Ui),
    ) -> egui::FullOutput {
        selector_frame(ctx, vec![], &mut draw);
        let frame = selector_frame(ctx, vec![], &mut draw);
        let pos = frame
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.size() / 2.)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {label}"));
        selector_frame(ctx, vec![egui::Event::PointerMoved(pos)], &mut draw);
        for pressed in [true, false] {
            selector_frame(
                ctx,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
                &mut draw,
            );
        }
        selector_frame(ctx, vec![], draw)
    }

    #[test]
    fn language_menu_uses_reader_geometry_and_closes_after_selection() {
        let mut state = settings_fixture();
        state.open();
        let ctx = egui::Context::default();
        let mut draw = |ui: &mut egui::Ui| system_settings(ui, &mut state);
        let out = click_label(&ctx, "English", &mut draw);
        assert!(egui::Popup::is_any_open(&ctx));
        fn matches_rect(shape: &egui::Shape, radius: u8) -> bool {
            match shape {
                egui::Shape::Rect(r) => {
                    r.corner_radius.nw == radius
                        && (r.rect.width() - SETTINGS_FONT_SELECT_WIDTH).abs() < 0.1
                }
                // Frames with shadows group the shadow and surface together.
                egui::Shape::Vec(parts) => parts.iter().any(|part| matches_rect(part, radius)),
                _ => false,
            }
        }
        for radius in [10, 16] {
            assert!(
                out.shapes.iter().any(|s| matches_rect(&s.shape, radius)),
                "radius {radius}"
            );
        }
        click_label(&ctx, "Follow system", &mut draw);
        assert!(!egui::Popup::is_any_open(&ctx));
        assert_eq!(state.draft_language, AppLanguage::System);
    }

    #[test]
    fn provider_menu_lists_choices_directly_and_closes_on_selection() {
        let mut state = settings_fixture();
        state.open();
        let ctx = egui::Context::default();
        let mut draw = |ui: &mut egui::Ui| ai_provider_settings(ui, &mut state);
        let out = click_label(&ctx, AiProviderKind::Custom.label(), &mut draw);
        assert!(!out.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "Search providers")
        }));
        assert!(egui::Popup::is_any_open(&ctx));
        click_label(&ctx, AiProviderKind::OpenAi.label(), &mut draw);
        assert_eq!(
            state.draft_plugin_settings.providers[0].kind,
            AiProviderKind::OpenAi
        );
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn provider_models_allow_multiple_picks_and_keep_the_last_selection() {
        let ctx = egui::Context::default();
        let mut selected = vec![AiModelConfig::language("Alpha")];
        let models = vec!["Alpha".to_owned(), "Beta".to_owned()];
        let mut draw = |ui: &mut egui::Ui| {
            provider_models_selector(
                ui,
                "id",
                &mut selected,
                Some(&models),
                false,
                None,
                AppLanguage::English,
            );
        };
        click_label(&ctx, "Alpha", &mut draw);
        click_label(&ctx, "Beta", &mut draw);
        assert!(egui::Popup::is_any_open(&ctx));
        click_label(&ctx, "Alpha", &mut draw);
        assert!(egui::Popup::is_any_open(&ctx));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "Beta");
    }

    #[test]
    fn font_menu_scrolls_to_current_family_before_selection() {
        let ctx = egui::Context::default();
        let families: Vec<_> = (0..160).map(|index| format!("Font {index}")).collect();
        let mut selected = families[120].clone();
        let mut draw = |ui: &mut egui::Ui| {
            font_family_selector(ui, "test-font", &mut selected, &families, None)
        };
        click_label(&ctx, "Font 120", &mut draw);
        click_label(&ctx, "Font 121", &mut draw);
        assert!(!egui::Popup::is_any_open(&ctx));
        assert_eq!(selected, "Font 121");
    }

    #[test]
    fn custom_provider_labels_are_localized_only_for_chinese_ui() {
        assert_eq!(
            ai_provider_kind_label(AppLanguage::SimplifiedChinese, AiProviderKind::Custom),
            "自定义"
        );
        assert_eq!(
            cloud_provider_kind_label(AppLanguage::SimplifiedChinese, CloudProviderKind::Custom),
            "自定义"
        );
        assert_eq!(
            ai_provider_kind_label(AppLanguage::English, AiProviderKind::Custom),
            "Custom"
        );
        assert_eq!(
            cloud_provider_kind_label(AppLanguage::English, CloudProviderKind::Custom),
            "Custom"
        );
        assert_eq!(
            cloud_provider_kind_label(AppLanguage::SimplifiedChinese, CloudProviderKind::CstCloud),
            "中国科技云"
        );
        assert_eq!(
            cloud_provider_kind_label(AppLanguage::English, CloudProviderKind::CstCloud),
            "cstcloud"
        );
    }

    #[test]
    fn system_interface_font_label_is_localized_without_changing_its_value() {
        assert_eq!(
            font_family_label(SYSTEM_INTERFACE_FONT, Some(AppLanguage::SimplifiedChinese)),
            "跟随系统"
        );
        assert_eq!(
            font_family_label(SYSTEM_INTERFACE_FONT, Some(AppLanguage::English)),
            SYSTEM_INTERFACE_FONT
        );
        assert_eq!(
            font_family_label(SYSTEM_INTERFACE_FONT, Some(AppLanguage::System)),
            AppLanguage::System.text("跟随系统", SYSTEM_INTERFACE_FONT)
        );
        assert_eq!(font_family_label("Arial", None), "Arial");
    }

    #[test]
    fn choice_buttons_use_content_width_with_uniform_horizontal_padding() {
        egui::__run_test_ui(|ui| {
            for size in [12.0, 18.0] {
                let font = egui::FontId::proportional(size);
                ui.style_mut()
                    .text_styles
                    .insert(egui::TextStyle::Button, font.clone());
                for (theme, icon, zh, en) in [
                    (AppTheme::System, Icon::Monitor, "系统", "System"),
                    (AppTheme::Light, Icon::Sun, "浅色", "Light"),
                    (AppTheme::Dark, Icon::Moon, "深色", "Dark"),
                ] {
                    for (language, label) in [
                        (AppLanguage::SimplifiedChinese, zh),
                        (AppLanguage::English, en),
                    ] {
                        assert_eq!(theme_option(language, theme), (icon, label));
                        let text =
                            ui.painter()
                                .layout_no_wrap(label.into(), font.clone(), palette().text);
                        let width = text.mesh_bounds.width();
                        let plain = crate::ui::choice_button(ui, label, false);
                        let with_icon = choice_icon_button(ui, icon, label, true);
                        assert!((plain.rect.width() - width - 20.0).abs() < 0.01);
                        assert!((with_icon.rect.width() - width - 40.0).abs() < 0.01);
                    }
                }
            }
        });
    }

    #[test]
    fn shortcut_label_column_starts_at_six_cjk_characters() {
        assert!(
            (shortcut_label_min_width() - crate::ui::scaled_font_size(12.0) * 6.0).abs() < 0.01
        );
    }

    #[test]
    fn captured_shortcuts_drop_the_cross_platform_command_alias() {
        assert_eq!(
            canonical_shortcut_modifiers(egui::Modifiers {
                ctrl: true,
                command: true,
                ..egui::Modifiers::NONE
            }),
            egui::Modifiers::CTRL
        );
        assert_eq!(
            canonical_shortcut_modifiers(egui::Modifiers {
                mac_cmd: true,
                command: true,
                ..egui::Modifiers::NONE
            }),
            egui::Modifiers::MAC_CMD
        );
    }

    #[test]
    fn shortcut_capture_waits_for_the_primary_key_in_a_chord() {
        for modifier in [
            egui::Key::ShiftLeft,
            egui::Key::ShiftRight,
            egui::Key::ControlLeft,
            egui::Key::ControlRight,
            egui::Key::AltLeft,
            egui::Key::AltRight,
            egui::Key::SuperLeft,
            egui::Key::SuperRight,
        ] {
            assert!(is_shortcut_modifier_key(modifier));
        }
        assert!(!is_shortcut_modifier_key(egui::Key::B));
        assert!(!is_shortcut_modifier_key(egui::Key::F11));
        assert!(!should_ignore_shortcut_capture_key(
            ShortcutAction::FocusFootnotes,
            egui::Key::AltLeft,
        ));
        assert!(should_ignore_shortcut_capture_key(
            ShortcutAction::FocusNote,
            egui::Key::AltLeft,
        ));
    }

    #[test]
    fn shortcut_capture_label_previews_held_modifiers() {
        egui::__run_test_ui(|ui| {
            assert_eq!(
                shortcut_capture_label(
                    ui.ctx(),
                    AppLanguage::SimplifiedChinese,
                    egui::Modifiers::NONE,
                ),
                "请按快捷键…"
            );
            let preview = shortcut_capture_label(
                ui.ctx(),
                AppLanguage::SimplifiedChinese,
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            );
            if cfg!(target_os = "macos") {
                assert!(preview.contains('⌃'));
                assert!(preview.contains('⇧'));
            } else {
                assert!(preview.contains("Ctrl"));
                assert!(preview.contains("Shift"));
            }
            assert!(preview.ends_with('…'));
            assert_eq!(
                shortcut_capture_label(
                    ui.ctx(),
                    AppLanguage::SimplifiedChinese,
                    egui::Modifiers::CTRL | egui::Modifiers::SHIFT | egui::Modifiers::ALT,
                ),
                "最多支持三个按键"
            );
        });
    }

    #[test]
    fn shortcut_labels_show_punctuation_symbols_instead_of_english_key_names() {
        egui::__run_test_ui(|ui| {
            let prefix = if cfg!(target_os = "macos") {
                "⌃"
            } else {
                "Ctrl+"
            };
            assert_eq!(
                shortcut_display_label(
                    ui.ctx(),
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Comma),
                ),
                format!("{prefix},")
            );
            assert_eq!(
                shortcut_display_label(
                    ui.ctx(),
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Semicolon),
                ),
                format!("{prefix};")
            );
            assert_eq!(
                shortcut_display_label(
                    ui.ctx(),
                    egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Quote),
                ),
                format!("{prefix}'")
            );
        });
    }
}
