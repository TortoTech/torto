use super::chrome::ReadingTab as Tab;
use super::DesktopReader;
use crate::ui::{Icon, palette};
use egui::Ui;
use crate::ui::popup_frame;

use super::ReaderOverlay;
use crate::preferences::{
    FocusStyle, ReaderTheme, ReadingMode,
    layout::ModeChoice,
    themes::{Theme, Themes},
};
use crate::settings::ReaderSettingsChange;
use crate::ui::{self, ActionTipExt};
use egui::{RichText, Vec2};
use rebook_layout::{SpreadMode, TypesettingMode};
use std::sync::Arc;

mod preview;

fn theme_icon(theme: &Theme) -> Icon {
    if theme.id == 0 {
        Icon::StandardTheme
    } else {
        Icon::UserTheme
    }
}

#[derive(Clone, Copy, PartialEq)]
enum After {
    Stay,
    Switch(u64),
    Delete(u64),
}
#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Cache(u64),
    Delete(u64),
    Changes(After),
    Name(Option<u64>, After),
}
impl Dialog {
    fn preview_action(self) -> Option<After> {
        match self {
            Self::Changes(after) | Self::Name(None, after) => Some(after),
            _ => None,
        }
    }
}
#[derive(Default)]
pub(super) struct Panel {
    pub(super) profiles: Arc<Themes>,
    tab: Tab,
    managing_themes: bool,
    dialog: Option<Dialog>,
    preview: Option<preview::Preview>,
    name: String,
    invalid: bool,
    focus: bool,
    return_focus: bool,
}
impl Panel {
    pub(super) fn dismiss(&mut self) -> bool {
        self.return_focus = matches!(self.dialog, Some(Dialog::Cache(_)));
        self.preview = None;
        // Escape dismisses a confirmation before leaving the inline list.
        self.dialog.take().is_some() || std::mem::take(&mut self.managing_themes)
    }
    pub(super) fn close(&mut self) {
        self.dialog = None;
        self.preview = None;
        self.managing_themes = false;
        self.return_focus = false;
    }
    fn open(&mut self, dialog: Dialog) {
        // "Save as" keeps the same comparison, including its filter.
        if !matches!((self.dialog, dialog),
            (Some(Dialog::Changes(a)), Dialog::Name(None, b)) if a == b)
        {
            self.preview = dialog.preview_action().map(|_| preview::Preview::new(self.profiles.clone()));
        }
        self.name.clear();
        self.invalid = false;
        self.focus = true;
        self.dialog = Some(dialog);
    }
}

fn row(
    ui: &mut Ui,
    options: &[(&str, Option<Icon>)],
    selected: usize,
    locked: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut clicked = None;
    let w = ((ui.available_width() + 4.) / options.len() as f32 - 4.).max(1.);
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 32.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            for (i, &(label, icon)) in options.iter().enumerate() {
                let disabled = locked(i);
                // Let the final cell absorb rounding so the right-anchored panel stays put.
                let width = if i + 1 == options.len() {
                    ui.available_width()
                } else {
                    w
                };
                let response = ui
                    .push_id(i, |ui| {
                        if disabled {
                            ui.multiply_opacity(0.48);
                        }
                        ui::sized_choice(ui, icon, label, i == selected, Some(width), false)
                    })
                    .inner;
                if !disabled && response.clicked() {
                    clicked = Some(i);
                }
            }
        },
    );
    clicked
}
fn title(ui: &mut Ui, text: &str, help: Option<&str>) {
    ui.horizontal(|ui| inline_title(ui, text, help));
}

fn inline_title(ui: &mut Ui, text: &str, help: Option<&str>) {
    let label = egui::Label::new(RichText::new(text).size(ui::scaled_font_size(13.5)));
    let spacing = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = 3.;
    let (mut pos, galley, response) = label.layout_in_ui(ui);
    ui.spacing_mut().item_spacing.x = spacing;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), text));
    // Align visible glyphs in the same row as the help icon and switch.
    let center = match help {
        Some(help) => ui::reading_help(ui, help).rect.center().y,
        None => response.rect.center().y,
    };
    pos.y = ui::visually_centered_text_y(center, &galley);
    ui.painter().galley(pos, galley, ui.visuals().text_color());
}

const LAYOUT_ROW_EXTRA_GAP: f32 = 8.;

fn control_height(ui: &Ui) -> f32 {
    (ui.text_style_height(&egui::TextStyle::Button) + 8.).max(32.)
}

fn control_row<R>(
    ui: &mut Ui,
    label: &str,
    help: Option<&str>,
    control: impl FnOnce(&mut Ui) -> R,
) -> R {
    let height = control_height(ui);
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            inline_title(ui, label, help);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control)
                .inner
        },
    )
    .inner
}

fn switch_row(
    ui: &mut Ui,
    label: &str,
    help: &str,
    checked: &mut bool,
    disabled_reason: Option<&str>,
    action: impl FnOnce(&mut Ui),
) -> bool {
    control_row(ui, label, Some(help), |ui| {
        let toggle = ui.add_enabled(disabled_reason.is_none(), |ui: &mut Ui| {
            crate::settings::toggle_switch(ui, checked)
        });
        toggle.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Switch, toggle.enabled(), *checked, label)
        });
        let changed = toggle.changed();
        if let Some(reason) = disabled_reason {
            toggle.disabled_action_tip(reason);
        }
        action(ui);
        changed
    })
}

fn layout_selector<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    current: T,
    options: &[(T, &str)],
) -> Option<T> {
    let (_, selected_name) = options.iter().find(|(value, _)| *value == current)?;
    let width = ui.available_width().min(160.);
    let button = control_row(ui, label, None, |ui| {
        ui::selector::button(ui, label, selected_name, None)
    });
    let mut chosen = current;
    ui::selector::menu(&button, width, |ui| {
        for &(value, name) in options {
            ui::selector::value(ui, &mut chosen, value, name);
        }
    });
    (chosen != current).then_some(chosen)
}

// Move only local presentation state across an internal reload. In particular,
// never carry a pending destructive confirmation to the replacement session.
pub(crate) struct PanelRestore {
    book: String,
    tab: Tab,
    managing_themes: bool,
    paused: bool,
}
impl DesktopReader {
    pub(crate) fn prepare_reading_tab(&mut self, last: Tab) {
        if !self.is_text_settings_open() {
            self.panel.tab = last;
        }
    }

    pub(crate) fn reading_tab(&self) -> Tab {
        self.panel.tab
    }

    pub(crate) fn reading_panel_snapshot(&self) -> PanelRestore {
        PanelRestore {
            book: self.book_id.clone(),
            tab: self.panel.tab,
            managing_themes: self.panel.managing_themes,
            paused: self.auto_content_paused(),
        }
    }
    pub(crate) fn restore_reading_panel(&mut self, saved: PanelRestore) {
        if self.book_id == saved.book {
            self.panel.tab = saved.tab;
            self.panel.managing_themes = saved.managing_themes;
            if saved.paused {
                self.pause_auto_content();
            }
        }
    }
    pub(crate) fn dismiss_reading_panel(&mut self) {
        if self.is_text_settings_open() {
            self.close_overlay();
        }
    }
    pub(super) fn text_settings_popup(&mut self, ctx: &egui::Context, right_inset: f32) {
        let open = self.ui.overlay == ReaderOverlay::TextSettings;
        let visible = ctx.animate_bool_with_time(
            egui::Id::unique("reader-text-settings-overlay-motion"),
            open,
            0.18,
        );
        if visible <= f32::EPSILON {
            return;
        }
        let screen = ui::overlay_rect(ctx);
        let width = (screen.width() - 32.).clamp(160., 420.);
        let id = egui::Id::unique("reader-text-settings-modal");
        let top = super::egui_view::TOOLBAR_HEIGHT + 8.;
        let area = ui::modal_area(ctx, id).default_width(width).anchor(
            egui::Align2::RIGHT_TOP,
            super::chrome::toolbar_popup_offset(right_inset, visible),
        );
        let frame =
            popup_frame(&ctx.global_style(), visible).inner_margin(egui::Margin::symmetric(20, 16));
        let content = Vec2::new(width, screen.height() - top - 16.) - frame.total_margin().sum();
        let nested = self.panel.dialog.is_some();
        let response = ui::modal(ctx, id, 0.06 * visible)
            .area(area)
            .frame(frame)
            .show(ctx, |ui| {
                if !open {
                    ui.disable();
                }
                self.reading_tabs(ui, visible, content);
            });
        if open && !nested && self.panel.dialog.is_none() && response.should_close() {
            self.close_overlay()
        }
        if open && let Some(dialog) = self.panel.dialog {
            self.reading_dialog(ctx, dialog);
        }
    }
    fn reading_tabs(&mut self, ui: &mut Ui, visible: f32, content: Vec2) {
        let lang = self.language;
        ui.multiply_opacity(visible);
        ui.set_width(content.x);
        // Reset the available height after switching from a shorter tab.
        ui.set_max_height(content.y.max(136.));
        ui.spacing_mut().item_spacing = Vec2::new(4., 5.);
        let w = (ui.available_width() - 12.) / 4.;
        ui.horizontal(|ui| {
            for (tab, label) in [
                (Tab::Theme, lang.text("主题", "Themes")),
                (Tab::Fonts, lang.text("字体", "Fonts")),
                (Tab::Layout, lang.text("布局", "Layout")),
                (Tab::Colors, lang.text("配色", "Colors")),
            ] {
                let b = ui::sized_choice(ui, None, label, self.panel.tab == tab, Some(w), false);
                if tab == Tab::Theme && preview::has_changes(&self.panel.profiles) {
                    ui.painter().circle_filled(
                        b.rect.right_top() + Vec2::new(-10., 9.),
                        2.5,
                        palette().text,
                    );
                }
                if b.clicked() && self.panel.tab != tab {
                    self.panel.managing_themes = false;
                    self.panel.tab = tab;
                }
            }
        });
        ui.separator();
        ui.add_space(10.);
        ui.spacing_mut().item_spacing = Vec2::new(8., 8.);
        // Reserve the full four-row layout even when scrolling hides the count selector.
        let row_gap = ui.spacing().item_spacing.y + LAYOUT_ROW_EXTRA_GAP;
        let body_height = (4. * control_height(ui) + 3. * row_gap).min(ui.available_height());
        let scroll = egui::ScrollArea::vertical()
            .id_salt(("reading-tab", self.panel.tab as u8))
            .min_scrolled_height(0.)
            .auto_shrink([false, self.panel.tab == Tab::Fonts]);
        match self.panel.tab {
            Tab::Theme => self.themes_tab(ui, scroll, body_height),
            Tab::Layout => {
                scroll
                    .max_height(body_height)
                    .show(ui, |ui| self.layout_tab(ui));
            }
            Tab::Colors => {
                scroll
                    .max_height(body_height)
                    .show(ui, |ui| self.color_tab(ui));
            }
            Tab::Fonts => {
                scroll.show(ui, |ui| {
                    let fixed = !self.focus_mode_allowed();
                    let help = lang.text(
                        "固定版式请使用右下角的缩放控件。",
                        "Use the zoom controls at the bottom right for fixed pages.",
                    );
                    title(ui, lang.text("字号", "Font size"), fixed.then_some(help));
                    ui.add_enabled_ui(!fixed, |ui| self.text_settings_menu(ui));
                });
            }
        }
    }

    fn edit_profiles(&mut self, edit: impl FnOnce(&mut Themes)) {
        let mut profiles = self.panel.profiles.clone();
        edit(Arc::make_mut(&mut profiles));
        self.request_settings_change(ReaderSettingsChange::Profiles(profiles))
    }

    fn focus_style_selector(&self, ui: &mut Ui) -> Option<FocusStyle> {
        let l = self.language;
        let label = l.text("聚焦样式", "Focus style");
        let options = [
            (
                FocusStyle::SurroundingDim,
                l.text("周边淡化", "Dim surroundings"),
            ),
            (
                FocusStyle::BackgroundHighlight,
                l.text("背景高亮", "Highlight"),
            ),
        ];
        layout_selector(ui, label, self.focus_style, &options)
    }

    fn layout_tab(&mut self, ui: &mut Ui) {
        let l = self.language;
        let fixed = !self.focus_mode_allowed();
        let focus = self.is_focus_mode() && !fixed;
        let spread = self.reader.style().spread;
        let paginated = !focus && spread != SpreadMode::Scroll;
        let current = if focus {
            0
        } else if paginated {
            1
        } else {
            2
        };
        let count = if paginated {
            spread
        } else {
            self.panel.profiles.draft.paginated_spread()
        };
        let auto = fixed && self.panel.profiles.draft.mode == ReadingMode::Focus;
        let modes = [
            (l.text("专注", "Focus"), Some(Icon::Target)),
            (
                if fixed {
                    l.text("分页", "Pages")
                } else {
                    l.text("分栏", "Columns")
                },
                Some(Icon::DoubleColumn),
            ),
            (l.text("滑动", "Scroll"), Some(Icon::ScrollPage)),
        ];
        // Keep the three buttons aligned with the last three of the four tabs.
        let mode_width = (ui.available_width() + ui::CHOICE_GAP) * 0.75 - ui::CHOICE_GAP;
        let choice = control_row(
            ui,
            l.text("翻页模式", "Page turning"),
            fixed.then_some(if auto {
                l.text(
                    "固定版式不支持专注，已自动切换到滑动。回到流式书籍会恢复专注。",
                    "Fixed pages use scrolling. Focus resumes in reflowable books.",
                )
            } else {
                l.text(
                    "固定版式不支持专注。",
                    "Focus is unavailable on fixed pages.",
                )
            }),
            |ui| {
                ui.set_max_width(mode_width.min(ui.available_width()));
                row(ui, &modes, current, |i| fixed && i == 0)
            },
        );
        if let Some(i) = choice
            && (i != current || auto)
        {
            let mode = [
                ModeChoice::Focus,
                ModeChoice::Classic(count),
                ModeChoice::Classic(SpreadMode::Scroll),
            ][i];
            self.request_settings_change(ReaderSettingsChange::Layout(mode))
        }
        if focus {
            ui.add_space(LAYOUT_ROW_EXTRA_GAP);
            if let Some(style) = self.focus_style_selector(ui) {
                self.edit_profiles(|t| t.draft.focus = style);
            }
        } else if paginated {
            ui.add_space(LAYOUT_ROW_EXTRA_GAP);
            let label = if fixed {
                l.text("分页数", "Pages per view")
            } else {
                l.text("分栏数", "Column count")
            };
            if let Some(next) = layout_selector(
                ui,
                label,
                count,
                &[(SpreadMode::Single, "1"), (SpreadMode::Double, "2")],
            ) {
                self.request_settings_change(ReaderSettingsChange::Layout(ModeChoice::Classic(
                    next,
                )));
            }
        }
        ui.add_space(LAYOUT_ROW_EXTRA_GAP);
        let markdown = self.format.is_markdown();
        let explanation = if markdown {
            l.text("Markdown 仅使用内置排版", "Markdown uses built-in formatting only.")
        } else { l.text(
            "当翻页模式选择「专注」时，仅能使用内置排版",
            "Focus mode only supports built-in formatting.",
        ) };
        // Display the effective layout without overwriting the saved classic preference.
        let mut book =
            fixed || (!markdown && !focus && self.configured_typesetting.mode == TypesettingMode::Book);
        let disabled_reason = if fixed {
            Some(l.text(
                "固定版式仅能使用书籍排版",
                "Fixed pages use the book’s formatting.",
            ))
        } else {
            (focus || markdown).then_some(explanation)
        };
        if switch_row(
            ui,
            l.text("使用书籍排版", "Use book formatting"),
            explanation,
            &mut book,
            disabled_reason,
            |_| {},
        ) {
            self.edit_profiles(|t| {
                t.draft.typesetting.mode = if book {
                    TypesettingMode::Book
                } else {
                    TypesettingMode::Unified
                };
            });
        }
        ui.add_space(LAYOUT_ROW_EXTRA_GAP);
        let help = l.text(
            "生效前提：\n\
             1. 书籍为流式版式，如流式版式的epub和重排后的PDF\n\
             2. 关闭「使用书籍排版」\n\
             3. 在「设置 - AI排版」中，已配置排版模型\n\
             \n\
             功能说明：\n\
             1. 补充未被识别的块（如脚注、引用、代码块等）\n\
             2. 公式图片转latex、公式符号说明、可视化",
            "Requirements\n\
             1. Reflowable text such as EPUB or reflowed PDF\n\
             2. “Use book formatting” is off\n\
             3. A model in Settings → AI layout\n\
             \n\
             Features\n\
             1. Identify missed footnotes, quotes and code blocks.\n\
             2. Convert formula images to LaTeX, explain symbols and generate charts.",
        );
        let mut enabled = self.plugin_settings.semantic_layout.enabled;
        if switch_row(
            ui,
            l.text("AI 排版", "AI layout"),
            help,
            &mut enabled,
            None,
            |ui| {
                let deleting = self.deleting_cache();
                let text = if deleting {
                    l.text("删除中…", "Deleting…")
                } else {
                    l.text("删除缓存", "Delete cache")
                };
                let b = ui.add_enabled(!deleting, |ui: &mut Ui| {
                    ui::colored_quiet_action_button(ui, text, palette().error_text)
                });
                if std::mem::take(&mut self.panel.return_focus) {
                    b.request_focus()
                }
                if b.clicked() {
                    if let Some(generation) = self.cache_to_delete() {
                        self.panel.open(Dialog::Cache(generation));
                    } else {
                        self.show_notice(
                            l.text(
                                "本书暂无可删除的 AI 排版缓存",
                                "No AI layout cache to delete for this book",
                            )
                            .into(),
                        );
                    }
                }
            },
        ) {
            if enabled && !book && self.plugin_settings.semantic_layout_endpoint().is_ok() {
                self.resume_content_after_navigation()
            }
            self.edit_profiles(|t| t.draft.ai = enabled)
        }
    }
    fn color_tab(&mut self, ui: &mut Ui) {
        let l = self.language;
        title(ui, l.text("亮度", "Brightness"), None);
        if let Some(n) =
            super::egui_view::brightness_slider(ui, self.panel.profiles.draft.brightness, l)
        {
            self.edit_profiles(|t| t.draft.brightness = n)
        }
        ui.add_space(8.);
        title(ui, l.text("背景色", "Background"), None);
        if let Some(i) = row(
            ui,
            &[
                (l.text("浅色", "Light"), Some(Icon::Sun)),
                (l.text("深色", "Dark"), Some(Icon::Moon)),
            ],
            usize::from(self.panel.profiles.draft.paper.is_dark()),
            |_| false,
        ) {
            self.request_settings_change(ReaderSettingsChange::Theme(ReaderTheme::from_dark(
                i == 1,
            )))
        }
    }
    fn themes_tab(&mut self, ui: &mut Ui, scroll: egui::ScrollArea, body_height: f32) {
        let l = self.language;
        let themes = self.panel.profiles.clone();
        let dirty = preview::has_changes(&themes);

        // Keep the actions reachable even when the theme list fills the window.
        let height = control_height(ui);
        let gap = 6.;
        let scroll =
            scroll.max_height((body_height - height - gap - ui.spacing().item_spacing.y).max(1.));
        let managing = self.panel.managing_themes;
        if managing {
            scroll.id_salt("reading-theme-management").show_rows(
                ui,
                ui::ICON_BUTTON_SIZE,
                themes.list.len(),
                |ui, rows| {
                    for row in rows {
                        // Show custom themes first, followed by the built-in standard theme.
                        let theme = themes.list.get(row + 1).unwrap_or(&themes.list[0]);
                        self.theme_management_row(ui, theme, dirty && theme.id == themes.selected);
                    }
                },
            );
        } else {
            scroll.show(ui, |ui| self.theme_choices(ui, &themes, dirty));
        }
        ui.add_space(gap);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            let size = Vec2::new(
                (ui.available_width() - ui.spacing().item_spacing.x) * 0.5,
                height,
            );
            if dirty && !managing {
                let save = l.text("保存当前设置", "Save current settings");
                if ui::settings_action_button(ui, save, true, Some(size)).clicked() {
                    self.panel.open(if themes.selected == 0 {
                        Dialog::Name(None, After::Stay)
                    } else {
                        Dialog::Changes(After::Stay)
                    });
                }
            } else {
                // Keep the management action in the right column in every state.
                ui.allocate_space(size);
            }
            let manage = if managing {
                l.text("退出管理", "Exit management")
            } else {
                l.text("管理主题", "Manage themes")
            };
            if ui::settings_action_button(ui, manage, false, Some(size)).clicked() {
                self.panel.managing_themes = !managing;
            }
        });
    }

    fn theme_management_row(&mut self, ui: &mut Ui, theme: &Theme, unsaved: bool) {
        let l = self.language;
        let name = if theme.id == 0 {
            l.text("标准", "Standard")
        } else {
            &theme.name
        };
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), ui::ICON_BUTTON_SIZE),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let actions = 2. * (ui::ICON_BUTTON_SIZE + ui.spacing().item_spacing.x);
                let size = Vec2::new(
                    (ui.available_width() - actions).max(1.),
                    ui::ICON_BUTTON_SIZE,
                );
                ui.allocate_ui_with_layout(
                    size,
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(size.x);
                        ui.spacing_mut().item_spacing.x = 6.;
                        let glyph = theme_icon(theme);
                        let (slot, image) = ui.allocate_exact_size(
                            Vec2::splat(ui::THEME_ICON_SIZE),
                            egui::Sense::hover(),
                        );
                        image.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Image,
                                ui.is_enabled(),
                                glyph.name(),
                            )
                        });
                        let (mut pos, text, label) =
                            egui::Label::new(name).truncate().layout_in_ui(ui);
                        label.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), name)
                        });
                        label.action_tip(name);
                        pos.y = ui::visually_centered_text_y(slot.center().y, &text);
                        ui::paint_icon(
                            ui,
                            ui::choice_icon_rect(ui, slot, &text),
                            glyph,
                            palette().muted,
                        );
                        ui.painter().galley(pos, text, ui.visuals().text_color());
                    },
                );
                if theme.id == 0 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut visible = !self.panel.profiles.hide_standard;
                        let toggle = crate::settings::toggle_switch(ui, &mut visible);
                        toggle.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Switch,
                                toggle.enabled(),
                                visible,
                                l.text("显示标准主题", "Show standard theme"),
                            )
                        });
                        if toggle.changed() {
                            self.edit_profiles(|t| t.hide_standard = !visible);
                        }
                    });
                    return;
                }
                if ui::icon_button(ui, Icon::Pencil)
                    .action_tip(l.text("重命名", "Rename"))
                    .clicked()
                {
                    self.panel.open(Dialog::Name(Some(theme.id), After::Stay));
                    self.panel.name.clone_from(&theme.name)
                }
                if ui::danger_icon_button(ui, Icon::Trash2)
                    .action_tip(l.text("删除", "Delete"))
                    .clicked()
                {
                    self.panel.open(if unsaved {
                        Dialog::Changes(After::Delete(theme.id))
                    } else {
                        Dialog::Delete(theme.id)
                    })
                }
            },
        );
    }

    fn theme_choices(&mut self, ui: &mut Ui, themes: &Themes, dirty: bool) {
        let temp = dirty && themes.selected == 0;
        let l = self.language;
        let custom = l.text("自定义", "Custom");
        let standard = l.text("标准", "Standard");
        let mut choices = Vec::new();
        if temp {
            choices.push((None, custom, Icon::UserTheme))
        }
        for p in &themes.list {
            if p.id == 0 && themes.hide_standard {
                continue;
            }
            choices.push((
                Some(p.id),
                if p.id == 0 { standard } else { p.name.as_str() },
                theme_icon(p),
            ))
        }
        let w = (ui.available_width() - 4.) * 0.5;
        for pair in choices.chunks(2) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                for &(id, label, glyph) in pair {
                    let selected = if temp {
                        id.is_none()
                    } else {
                        id == Some(themes.selected)
                    };
                    let response =
                        ui::sized_choice(ui, Some(glyph), label, selected, Some(w), true);
                    if response.clicked()
                        && !selected
                        && let Some(id) = id
                    {
                        if dirty {
                            self.panel.open(Dialog::Changes(After::Switch(id)))
                        } else {
                            self.edit_profiles(|t| t.select(id))
                        }
                    }
                }
            });
        }
    }

    fn finish_theme(&mut self, mut themes: Themes, after: After) {
        self.panel.dismiss();
        match after {
            After::Stay => {}
            After::Switch(id) => themes.select(id),
            After::Delete(id) => self.panel.open(Dialog::Delete(id)),
        }
        self.request_settings_change(ReaderSettingsChange::Profiles(Arc::new(themes)));
    }
    fn reading_dialog(&mut self, ctx: &egui::Context, dialog: Dialog) {
        let mut refreshed = false;
        if let Some(after) = dialog.preview_action() {
            let preview = self.panel.preview.as_mut().expect("save dialog has a preview");
            match preview.sync(&self.panel.profiles, after) {
                preview::Sync::Current => {}
                preview::Sync::Updated => refreshed = true,
                preview::Sync::Obsolete => {
                    self.panel.dismiss();
                    self.show_notice(self.language.text(
                        "主题已变更，请重新选择。",
                        "Themes have changed. Please select a theme again.",
                    ).into());
                    return;
                }
            }
        }
        let id = egui::Id::unique("reader-theme-action");
        let focus = std::mem::take(&mut self.panel.focus);
        let frame = popup_frame(&ctx.global_style(), 1.).inner_margin(20);
        let response = ui::modal(ctx, id, 0.24)
            .frame(frame)
            .show(ctx, |ui| {
                let screen = ui::overlay_rect(ctx);
                let width = if self.panel.preview.is_some() {
                    ui::interface_size(540.).max(540.) - frame.total_margin().sum().x
                } else {
                    344.
                };
                ui.set_width((screen.width() - 68.).clamp(160., width));
                ui.set_max_height((screen.height() - 68.).max(160.));
                // Ignore a click or Enter meant for the previous snapshot.
                if refreshed {
                    ctx.request_repaint();
                    ui.disable();
                }
                ui.spacing_mut().item_spacing = Vec2::new(8., 14.);
                self.render_dialog(ui, ctx, dialog, focus);
            });
        if response.should_close() && self.panel.dialog == Some(dialog) {
            self.panel.dismiss();
        }
    }
    fn render_dialog(&mut self, ui: &mut Ui, ctx: &egui::Context, dialog: Dialog, focus: bool) {
        let l = self.language;
        let p = self.panel.profiles.clone();
        let cancel = l.text("取消", "Cancel");
        let delete = l.text("删除", "Delete");
        match dialog {
            Dialog::Cache(generation) => {
                ui.label(l.text(
                    "删除本书的 AI 排版缓存后，正文译文缓存和手动生成的段落可视化也会被删除。目录译文和翻译术语表会保留。",
                    "Deleting this book’s AI layout cache also deletes body translations and manually generated passage charts. The translated table of contents and glossary are kept.",
                ));
                ui::dialog_actions(ui, |ui| {
                    if ui::dialog_danger_button(ui, delete).clicked() {
                        self.panel.dismiss();
                        self.delete_reading_cache(generation, ctx, &ui::background_runtime(ctx));
                    }
                    let b = ui::dialog_action_button(ui, cancel, false);
                    if focus {
                        b.request_focus()
                    }
                    if b.clicked() {
                        self.panel.dismiss();
                    }
                });
            }
            Dialog::Name(rename, after) => {
                if let Some(preview) = &self.panel.preview {
                    preview.heading(ui, l, dialog);
                } else {
                    ui.heading(l.text("重命名主题", "Rename theme"));
                }
                let entry = ui::singleline_field(
                    ui,
                    ui.available_width(),
                    egui::TextEdit::singleline(&mut self.panel.name)
                        .char_limit(30)
                        .hint_text(l.text("主题名称", "Theme name")),
                );
                if focus {
                    entry.request_focus()
                }
                if self.panel.invalid {
                    ui.colored_label(
                        palette().error_text,
                        l.text("请输入不同的主题名称。", "Choose a different name."),
                    );
                }
                if let Some(preview) = &mut self.panel.preview {
                    preview.show(ui, l, control_height(ui));
                }
                ui::dialog_actions(ui, |ui| {
                    let confirm = ui::dialog_action_button(ui, l.text("确定", "OK"), true);
                    if ui::dialog_action_button(ui, cancel, false).clicked() {
                        self.panel.dismiss();
                    } else if confirm.clicked()
                        || (entry.enabled() && entry.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let name = self.panel.name.trim().to_string();
                        if !p.name_ok(&name, rename) {
                            self.panel.invalid = true;
                            return;
                        }
                        if let Some(id) = rename {
                            self.edit_profiles(|t| {
                                if let Some(item) = t.list.iter_mut().find(|t| t.id == id) {
                                    item.name = name
                                }
                            });
                            self.panel.dismiss();
                        } else {
                            let mut t = (*p).clone();
                            t.add(name);
                            self.finish_theme(t, after)
                        }
                    }
                });
            }
            Dialog::Changes(after) => {
                use preview::Action;
                let preview = self.panel.preview.as_mut().expect("save dialog has a preview");
                match preview.changes(ui, l, after) {
                    Some(Action::Update) => {
                        let mut themes = (*p).clone();
                        themes.update();
                        self.finish_theme(themes, after);
                    }
                    Some(Action::Copy) => self.panel.open(Dialog::Name(None, after)),
                    Some(Action::Discard) => {
                        if let After::Delete(id) = after {
                            self.panel.open(Dialog::Delete(id))
                        } else {
                            self.finish_theme((*p).clone(), after)
                        }
                    }
                    Some(Action::Cancel) => { self.panel.dismiss(); }
                    None => {}
                }
            }
            Dialog::Delete(target) => {
                if let Some(theme) = p.list.iter().find(|t| t.id == target) {
                    ui.label(format!(
                        "{}「{}」？",
                        l.text("删除主题", "Delete theme "),
                        theme.name
                    ));
                    if target == p.selected {
                        ui.label(l.text(
                            "删除后将切回标准主题。",
                            "The standard theme will be applied.",
                        ));
                    }
                    ui::dialog_actions(ui, |ui| {
                        if ui::dialog_danger_button(ui, delete).clicked() {
                            self.edit_profiles(|t| t.remove(target));
                            self.panel.dismiss();
                        }
                        if ui::dialog_action_button(ui, cancel, false).clicked() {
                            self.panel.dismiss();
                        }
                    });
                } else {
                    self.panel.dismiss();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::{PdfOcrViewMode, PdfOriginalTaskMessage, open_reader};
    use egui::{Pos2, Rect};
    #[test]
    fn last_tab_follows_the_reader_across_books_without_sharing_dialogs() {
        let mut prefs = super::super::chrome::ReaderUiPreferences::default();
        let (mut first, _, _) = crate::reader::semantic_layout::tests::fixture();
        let (mut second, _, _) = crate::reader::semantic_layout::tests::fixture();
        second.book_id = "other-book".into();
        for tab in [Tab::Fonts, Tab::Theme, Tab::Colors, Tab::Layout] {
            first.prepare_reading_tab(prefs.reading_tab());
            first.set_overlay(ReaderOverlay::TextSettings);
            first.panel.tab = tab;
            first.panel.managing_themes = tab == Tab::Theme;
            first.prepare_reading_tab(prefs.reading_tab());
            assert_eq!(first.reading_tab(), tab);
            prefs.remember_tab(first.reading_tab());
            first.close_overlay();
            second.prepare_reading_tab(prefs.reading_tab());
            second.set_overlay(ReaderOverlay::TextSettings);
            assert_eq!(second.reading_tab(), tab);
            assert!(!second.panel.managing_themes && second.panel.dialog.is_none());
            second.dismiss_reading_panel();
            std::mem::swap(&mut first, &mut second);
        }
    }

    #[test]
    fn reading_tabs_settle_without_repaints_and_keep_the_tab_across_font_reload() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.language = crate::preferences::AppLanguage::SimplifiedChinese;
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            reader.language,
            runtime.handle(),
        );
        // Exercise wide labels even on CI machines without a CJK system font.
        ctx.all_styles_mut(|style| style.spacing.button_padding.x = 14.);
        reader.open_text_settings();
        let profiles = Arc::make_mut(&mut reader.panel.profiles);
        for n in 0..32 {
            profiles.add(format!(
                "很长的自定义主题名称用于检查列表和按钮是否越界 {n}"
            ));
        }
        let mut time = 0.0;
        let mut layout_height = None;
        for (tab, managing) in [
            (Tab::Layout, false),
            (Tab::Fonts, false),
            (Tab::Theme, false),
            (Tab::Theme, true),
            (Tab::Colors, false),
            (Tab::Fonts, false),
        ] {
            reader.panel.tab = tab;
            reader.panel.managing_themes = managing;
            let mut delay = std::time::Duration::ZERO;
            for _ in 0..12 {
                time += 0.2;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 520.))),
                        time: Some(time),
                        ..Default::default()
                    },
                    |_| reader.text_settings_popup(&ctx, 0.),
                );
                delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                output.textures_delta.clear();
                // Check the first frame of each switch too. A one-frame overflow
                // moves the right-anchored popup on the following frame.
                let rect = ctx
                    .memory(|m| m.area_rect(egui::Id::unique("reader-text-settings-modal")))
                    .unwrap();
                assert_eq!((rect.left(), rect.right()), (364., 784.));
                assert!(rect.bottom() <= 504., "{rect:?}");
                if tab != Tab::Fonts {
                    assert_eq!(
                        rect.height(),
                        *layout_height.get_or_insert(rect.height()),
                        "tab={} managing={managing}",
                        tab as u8
                    );
                }
                if tab == Tab::Theme {
                    let label = if managing {
                        "退出管理"
                    } else {
                        "管理主题"
                    };
                    assert!(
                        output.shapes.iter().any(|s| matches!(&s.shape,
                            egui::Shape::Text(t) if t.galley.text() == label
                                && s.clip_rect.contains_rect(t.visual_bounding_rect())
                                && rect.contains_rect(t.visual_bounding_rect())
                        )),
                        "missing visible {label}"
                    );
                }
            }
            assert_eq!(delay, std::time::Duration::MAX, "tab={}", tab as u8);
        }
        reader.pause_auto_content();
        let (mut reopened, _, _) = crate::reader::semantic_layout::tests::fixture();
        reopened.restore_reading_panel(reader.reading_panel_snapshot());
        assert!(reopened.panel.tab == Tab::Fonts && reopened.auto_content_paused());
    }

    #[test]
    fn theme_and_page_icons_center_on_visible_names() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.language = crate::preferences::AppLanguage::SimplifiedChinese;
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            reader.language,
            runtime.handle(),
        );
        let mut themes = Themes::default();
        themes.add("Evening".into());
        for scale in [1., 1.25, 2.] {
            ctx.set_pixels_per_point(scale);
            let mut output = ctx.run_ui(Default::default(), |ui| {
                for (icon, name) in [
                    (Icon::Target, "专注"),
                    (Icon::DoubleColumn, "分栏"),
                    (Icon::DoubleColumn, "分页"),
                    (Icon::ScrollPage, "滑动"),
                    (Icon::StandardTheme, "标准"),
                    (Icon::UserTheme, "Evening"),
                ] {
                    ui::sized_choice(ui, Some(icon), name, true, Some(120.), false);
                }
                for theme in &themes.list {
                    reader.theme_management_row(ui, theme, false);
                }
            });
            output.textures_delta.clear();
            use egui::emath::GuiRounding;
            let mut icon = None;
            let mut checked = 0;
            for s in &output.shapes {
                match &s.shape {
                    egui::Shape::Rect(r) if r.fill_texture_id() != egui::TextureId::default() => {
                        icon = Some(r.rect)
                    }
                    egui::Shape::Text(t) => {
                        let icon = icon.take().expect("icon before label");
                        let name = t.galley.text();
                        let center =
                            t.pos.y.round_to_pixels(scale) + t.galley.mesh_bounds.center().y;
                        assert!(
                            (icon.center().y - center).abs() < 0.01,
                            "{name} at {scale}x"
                        );
                        let size = if matches!(name, "标准" | "Evening") {
                            18.
                        } else {
                            14.
                        };
                        assert!(
                            (icon.width() - size).abs() * scale <= 1.01,
                            "{name} at {scale}x {icon:?}"
                        );
                        assert!((icon.width() - icon.height()).abs() < 0.01);
                        checked += 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(checked, 8);
        }
    }

    #[test]
    fn help_icon_centers_on_visible_title_glyphs() {
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            crate::preferences::AppLanguage::English,
            runtime.handle(),
        );
        let mut output = ctx.run_ui(Default::default(), |ui| {
            title(ui, "Use book formatting", Some("Help"));
        });
        output.textures_delta.clear();
        let mut text = None;
        let mut icon = None;
        for shape in &output.shapes {
            match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "Use book formatting" => {
                    text = Some(t.visual_bounding_rect());
                }
                egui::Shape::Rect(r) if r.rect.size() == Vec2::splat(16.) => icon = Some(r.rect),
                _ => {}
            }
        }
        let text = text.expect("visible title");
        let icon = icon.expect("rendered help icon");
        assert!(icon.left() > text.right());
        assert!((icon.center().y - text.center().y).abs() < 0.5);
    }

    #[test]
    fn book_formatting_switch_shows_effective_mode_and_preserves_classic_preference() {
        use TypesettingMode::{Book, Unified};
        use rebook_formats::BookFormat::{Epub, Pdf};
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.language = crate::preferences::AppLanguage::English;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        for (format, mode, preference, checked, disabled) in [
            (Epub, ReadingMode::Classic, Unified, false, false),
            (Epub, ReadingMode::Classic, Book, true, false),
            (Epub, ReadingMode::Focus, Book, false, true),
            (Pdf, ReadingMode::Classic, Unified, true, true),
        ] {
            reader.format = format;
            reader.reading_mode = mode;
            reader.configured_typesetting.mode = preference;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| reader.layout_tab(ui));
            output.textures_delta.clear();
            let nodes = output.platform_output.accesskit_update.unwrap().nodes;
            let switch = |label: &str| {
                &nodes
                    .iter()
                    .find(|(_, n)| n.role() == egui::Role::Switch && n.label() == Some(label))
                    .unwrap()
                    .1
            };
            let book = switch("Use book formatting");
            assert_eq!(book.toggled(), Some(checked.into()));
            assert_eq!(book.is_disabled(), disabled);
            assert!(!switch("AI layout").is_disabled());
            assert_eq!(reader.configured_typesetting.mode, preference);
            assert!(reader.take_settings_change_request().is_none());
        }
    }

    #[test]
    fn focus_selector_matches_settings_button_at_rest_on_hover_and_press() {
        let colors = |selector: bool| {
            let ctx = egui::Context::default();
            let draw = |events| {
                let mut rect = Rect::NOTHING;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        rect = if selector {
                            ui::selector::button(ui, "Focus style", "Highlight", None)
                        } else {
                            ui::settings_action_button(ui, "Highlight", false, None)
                        }
                        .rect;
                    },
                );
                output.textures_delta.clear();
                let fill = output
                    .shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.rect == rect => Some(r.fill),
                        _ => None,
                    })
                    .unwrap();
                (rect, fill)
            };
            let (rect, idle) = draw(vec![]);
            let pos = rect.center();
            let (hover_rect, hover) = draw(vec![egui::Event::PointerMoved(pos)]);
            let (press_rect, press) = draw(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(rect, hover_rect);
            assert_eq!(rect, press_rect);
            assert_eq!(idle, palette().surface);
            assert_ne!(idle, hover);
            assert_ne!(hover, press);
            [idle, hover, press]
        };
        assert_eq!(colors(true), colors(false));
    }

    #[test]
    fn popup_tabs_and_choices_use_one_row_per_group() {
        let (mut reader, section, _) = crate::reader::semantic_layout::tests::fixture();
        reader.language = crate::preferences::AppLanguage::English;
        reader.reading_mode = ReadingMode::Focus;
        reader.focus_style = FocusStyle::SurroundingDim;
        reader.set_overlay(ReaderOverlay::TextSettings);
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            reader.language,
            runtime.handle(),
        );
        ctx.enable_accesskit();
        let frame = |reader: &mut DesktopReader, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 650.))),
                    events,
                    ..Default::default()
                },
                |_| reader.text_settings_popup(&ctx, 0.),
            );
            output.textures_delta.clear();
            let mut targets = output
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) => {
                        Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                    }
                    _ => None,
                })
                .collect::<std::collections::HashMap<_, _>>();
            for (_, node) in output.platform_output.accesskit_update.unwrap().nodes {
                let label = if node.role() == egui::Role::TextInput {
                    Some("name field")
                } else {
                    node.label()
                };
                if let (Some(label), Some(b)) = (label, node.bounds())
                    && (matches!(
                        node.role(),
                        egui::Role::Switch
                            | egui::Role::ComboBox
                            | egui::Role::MenuItemRadio
                            | egui::Role::RadioButton
                    ) || matches!(
                        label,
                        "Save current settings"
                            | "Manage themes"
                            | "Exit management"
                            | "Filter"
                            | "name field"
                            | "Cancel"
                            | "OK"
                    ) || [
                        Icon::UserTheme.name(),
                        Icon::Pencil.name(),
                        Icon::Trash2.name(),
                    ]
                    .contains(&label))
                {
                    targets.insert(
                        label.to_owned(),
                        Rect::from_min_max(
                            egui::pos2(b.x0 as f32, b.y0 as f32),
                            egui::pos2(b.x1 as f32, b.y1 as f32),
                        ),
                    );
                }
            }
            targets
        };
        frame(&mut reader, vec![]);
        let rows = frame(&mut reader, vec![]);
        for key in [
            "Themes",
            "Fonts",
            "Layout",
            "Colors",
            "Focus",
            "Columns",
            "Scroll",
            "Focus style",
            "Dim surroundings",
            "Use book formatting",
            "Delete cache",
        ] {
            assert!(rows.contains_key(key), "missing {key} in {rows:?}")
        }
        assert!((rows["Delete cache"].center().y - rows["AI layout"].center().y).abs() < 1.);
        assert!(
            !rows.contains_key("Highlight")
                && !rows.contains_key("Original")
                && !rows.contains_key("Override")
        );
        assert_eq!(
            rows["Use book formatting"].x_range(),
            rows["AI layout"].x_range()
        );
        assert_eq!(rows["Focus style"].right(), rows["AI layout"].right());
        assert!(!rows.contains_key("Column count") && !rows.contains_key("Pages per view"));
        assert!(rows["Page turning"].right() < rows["Focus"].left());
        assert!((rows["Page turning"].center().y - rows["Focus"].center().y).abs() < 3.);
        // A longer localized title may leave less than three full cells.
        assert!(rows["Focus"].width() <= rows["Fonts"].width());
        assert_eq!(rows["Scroll"].right(), rows["Colors"].right());
        reader.language = crate::preferences::AppLanguage::SimplifiedChinese;
        let chinese = frame(&mut reader, vec![]);
        for (mode, tab) in [("专注", "字体"), ("分栏", "布局"), ("滑动", "配色")] {
            assert_eq!(chinese[mode].x_range(), chinese[tab].x_range());
        }
        reader.language = crate::preferences::AppLanguage::English;
        for pair in [["Focus", "Columns"], ["Columns", "Scroll"]] {
            assert!(rows[pair[0]].right() < rows[pair[1]].left());
            assert!((rows[pair[0]].center().y - rows[pair[1]].center().y).abs() < 3.);
        }
        let click = |reader: &mut DesktopReader, label: &str| {
            let buttons = frame(reader, vec![]);
            let pos = buttons
                .get(label)
                .unwrap_or_else(|| panic!("Cannot click {label} in {buttons:?}"))
                .center();
            frame(reader, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    reader,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
            frame(reader, vec![])
        };
        click(&mut reader, "Use book formatting");
        assert!(reader.take_settings_change_request().is_none());
        click(&mut reader, "Focus style");
        let options = frame(&mut reader, vec![]);
        assert!(options.contains_key("Highlight"));
        assert!(!options.contains_key("Dim the content around the current paragraph."));
        assert!(!options.contains_key("Highlight the current paragraph’s background."));
        assert!(options["Highlight"].height() < 44.);
        let menu_margin = popup_frame(&ctx.global_style(), 1.).total_margin().sum().x;
        assert_eq!(options["Highlight"].width() + menu_margin, 160.);
        assert_eq!(
            options["Highlight"].x_range(),
            options["Dim surroundings"].x_range()
        );
        click(&mut reader, "Highlight");
        assert!(matches!(reader.take_settings_change_request(),
            Some(ReaderSettingsChange::Profiles(p)) if p.draft.focus == FocusStyle::BackgroundHighlight));
        assert!(!egui::Popup::is_any_open(&ctx) && reader.is_text_settings_open());
        click(&mut reader, "Columns");
        assert_eq!(
            reader.take_settings_change_request(),
            Some(ReaderSettingsChange::Layout(ModeChoice::Classic(
                SpreadMode::Double
            )))
        );
        assert!(reader.ui.overlay == ReaderOverlay::TextSettings);
        reader.reading_mode = ReadingMode::Classic;
        let format = reader.format;
        for (kind, mode, count) in [
            (rebook_formats::BookFormat::Epub, "Columns", "Column count"),
            (rebook_formats::BookFormat::Pdf, "Pages", "Pages per view"),
        ] {
            reader.format = kind;
            for (before, choice, after) in [
                (SpreadMode::Double, "1", SpreadMode::Single),
                (SpreadMode::Single, "2", SpreadMode::Double),
            ] {
                let mut style = reader.reader.style();
                style.spread = before;
                reader.reader.set_style(style).unwrap();
                let row = frame(&mut reader, vec![]);
                assert!(row.contains_key(mode) && !row.contains_key("Focus style"));
                assert!(row[count].top() > row[mode].bottom());
                assert_eq!(row[count].right(), rows["Focus style"].right());
                let choices = click(&mut reader, count);
                assert!(choices.contains_key("1") && choices.contains_key("2"));
                assert!(!choices.contains_key("3"));
                assert_eq!(choices["1"].width(), options["Highlight"].width());
                click(&mut reader, choice);
                assert_eq!(
                    reader.take_settings_change_request(),
                    Some(ReaderSettingsChange::Layout(ModeChoice::Classic(after)))
                );
                assert!(!egui::Popup::is_any_open(&ctx) && reader.is_text_settings_open());
            }
            let mut style = reader.reader.style();
            style.spread = SpreadMode::Scroll;
            reader.reader.set_style(style).unwrap();
            let scroll = frame(&mut reader, vec![]);
            for hidden in ["Focus style", "Column count", "Pages per view"] {
                assert!(!scroll.contains_key(hidden));
            }
        }
        reader.format = format;
        let colors = click(&mut reader, "Colors");
        assert!(colors.contains_key("Brightness"));
        let apply_profiles = |reader: &mut DesktopReader| {
            let Some(ReaderSettingsChange::Profiles(profiles)) =
                reader.take_settings_change_request()
            else {
                panic!("expected updated themes");
            };
            reader.panel.profiles = profiles;
            frame(reader, vec![])
        };
        reader.panel.profiles = Arc::new(Themes::default());
        let themes = click(&mut reader, "Themes");
        assert!(themes.contains_key("Standard"));
        assert!(!themes.contains_key("Save current settings"));
        let manage = themes["Manage themes"];
        let panel = ctx
            .memory(|m| m.area_rect(egui::Id::unique("reader-text-settings-modal")))
            .unwrap();
        assert!((manage.left() - panel.center().x - 2.).abs() < 1.);
        assert!((manage.right() - panel.right() + 21.).abs() < 1.);
        let standard = click(&mut reader, "Manage themes");
        assert!(reader.panel.managing_themes && reader.panel.dialog.is_none());
        assert_eq!(
            standard["Show standard theme"].x_range(),
            rows["AI layout"].x_range()
        );
        assert!(
            !standard.contains_key(Icon::Pencil.name())
                && !standard.contains_key(Icon::Trash2.name())
        );
        let draft = reader.panel.profiles.draft.clone();
        click(&mut reader, "Show standard theme");
        assert!(apply_profiles(&mut reader).contains_key("Show standard theme"));
        assert_eq!(reader.panel.profiles.draft, draft);
        assert!(!reader.panel.profiles.dirty());
        let hidden = click(&mut reader, "Exit management");
        assert!(!hidden.contains_key("Standard"));
        assert_eq!(hidden["Manage themes"], manage);
        click(&mut reader, "Manage themes");
        click(&mut reader, "Show standard theme");
        apply_profiles(&mut reader);
        assert!(click(&mut reader, "Exit management").contains_key("Standard"));

        let brightness = reader.panel.profiles.draft.brightness;
        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 70;
        let modified = frame(&mut reader, vec![]);
        let save = modified["Save current settings"];
        assert_eq!(modified["Manage themes"], manage);
        assert_eq!(save.size(), manage.size());
        assert!(save.right() < manage.left());
        assert!((save.center().y - manage.center().y).abs() < 2.);
        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = brightness;
        assert!(!frame(&mut reader, vec![]).contains_key("Save current settings"));

        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 70;
        click(&mut reader, "Save current settings");
        let check_name_dialog = |reader: &mut DesktopReader| {
            let dialog = frame(reader, vec![]);
            let field = dialog["name field"];
            let confirm = dialog["OK"];
            let cancel = dialog["Cancel"];
            assert_eq!(field.height(), 36.);
            assert!((confirm.right() - field.right()).abs() < 1.);
            assert!(cancel.left() > field.center().x && cancel.right() < confirm.left());
            assert_eq!(cancel.center().y, confirm.center().y);
        };
        check_name_dialog(&mut reader);
        let preview = frame(&mut reader, vec![]);
        let bounds = ctx.memory(|m| m.area_rect(egui::Id::unique("reader-theme-action"))).unwrap();
        assert!((bounds.width() - 540.).abs() < 1., "theme preview bounds: {bounds:?}");
        for label in ["Based on “Standard”", "Before", "After", "Filter", "Brightness"] {
            assert!(preview.contains_key(label), "missing {label}");
        }
        assert!(!preview.contains_key("Page turning"));
        assert!(preview["100%"].right() < preview["70%"].left());
        assert!(!preview.contains_key("Changes") && !preview.contains_key("All settings"));
        assert!(preview["Before"].right() < preview["After"].left());
        assert!(preview["After"].right() < preview["Filter"].left());
        assert!((preview["Filter"].center().y - preview["After"].center().y).abs() < 3.);
        let show_all = |reader: &mut DesktopReader| {
            let menu = click(reader, "Filter");
            assert!(menu["All"].bottom() < menu["Modified"].top());
            let result = click(reader, "All");
            assert!(!result.contains_key("All") && !result.contains_key("Modified"));
            assert!(result.contains_key("Page turning") && result.contains_key("Focus"));
            result
        };
        let all = show_all(&mut reader);
        let all_bounds = ctx.memory(|m| m.area_rect(egui::Id::unique("reader-theme-action"))).unwrap();
        assert_eq!(all_bounds.width(), bounds.width());
        assert!(all["OK"].bottom() < 650.);
        reader.panel.name = "Evening".into();
        click(&mut reader, "OK");
        let saved = apply_profiles(&mut reader);
        assert!(saved.contains_key("Evening") && !saved.contains_key("Save current settings"));
        let id = reader.panel.profiles.selected;

        // Switching away from a named theme saves the draft and selects the
        // destination in a single settings change, without another prompt.
        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 75;
        click(&mut reader, "Standard");
        let switching = frame(&mut reader, vec![]);
        assert!(!switching.contains_key("Page turning"), "new previews must start on Modified");
        assert!(switching.contains_key("Unsaved changes to “Evening”"));
        assert!(switching.contains_key("Switch to “Standard”"));
        assert!(switching.contains_key("70%") && switching.contains_key("75%"));
        assert!(!switching.contains_key("100%"));
        click(&mut reader, "Save");
        assert!(reader.panel.dialog.is_none(), "Save prompted again");
        apply_profiles(&mut reader);
        assert_eq!(reader.panel.profiles.selected, 0);
        assert_eq!(reader.panel.profiles.draft.brightness, brightness);
        assert_eq!(reader.panel.profiles.list.len(), 2);
        assert!(!reader.panel.profiles.dirty());

        // The built-in theme cannot be overwritten.
        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 65;
        click(&mut reader, "Evening");
        let prompt = frame(&mut reader, vec![]);
        assert!(prompt.contains_key("Save as") && !prompt.contains_key("Save"));
        click(&mut reader, "Discard");
        apply_profiles(&mut reader);
        assert_eq!(reader.panel.profiles.selected, id);
        assert_eq!(reader.panel.profiles.draft.brightness, 75);

        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 80;
        click(&mut reader, "Standard");
        show_all(&mut reader);
        click(&mut reader, "Save as");
        check_name_dialog(&mut reader);
        assert!(frame(&mut reader, vec![]).contains_key("Page turning"));
        click(&mut reader, "Filter");
        let filtered = click(&mut reader, "Modified");
        assert!(!filtered.contains_key("Page turning") && filtered.contains_key("Brightness"));
        click(&mut reader, "Cancel");
        assert!(reader.panel.dialog.is_none());
        assert!(reader.take_settings_change_request().is_none());
        assert_eq!(reader.panel.profiles.selected, id);
        assert_eq!(reader.panel.profiles.draft.brightness, 80);
        assert!(reader.panel.profiles.dirty());
        click(&mut reader, "Manage themes");
        let managing = frame(&mut reader, vec![]);
        assert!(!managing.contains_key("Save current settings"));
        assert_eq!(managing["Exit management"].x_range(), manage.x_range());
        click(&mut reader, "Exit management");
        click(&mut reader, "Save current settings");
        let changes = frame(&mut reader, vec![]);
        assert!(!changes.contains_key("Page turning") && changes.contains_key("Brightness"));
        assert!(changes.contains_key("Update “Evening”") && changes.contains_key("After"));
        // A second window changes the shared draft while the button is down.
        let pos = changes["Update"].center();
        let press = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(&mut reader, vec![egui::Event::PointerMoved(pos), press(true)]);
        Arc::make_mut(&mut reader.panel.profiles).draft.brightness = 85;
        frame(&mut reader, vec![press(false)]);
        assert!(reader.take_settings_change_request().is_none());
        let refreshed = frame(&mut reader, vec![]);
        assert!(refreshed.contains_key("85%") && !refreshed.contains_key("80%"));
        click(&mut reader, "Update");
        assert!(!apply_profiles(&mut reader).contains_key("Save current settings"));
        assert_eq!(reader.panel.profiles.selected_theme().unwrap().values.brightness, 85);
        click(&mut reader, "Manage themes");
        let actions = frame(&mut reader, vec![]);
        assert!(reader.panel.managing_themes && reader.panel.dialog.is_none());
        assert!(actions.contains_key("Exit management") && actions.contains_key("Evening"));
        assert!(actions.contains_key("Show standard theme") && actions.contains_key("Standard"));
        assert!(actions["Evening"].bottom() < actions["Standard"].top());
        for hidden in ["Save current settings", "Manage themes", "Done"] {
            assert!(!actions.contains_key(hidden));
        }
        let panel = ctx
            .memory(|m| m.area_rect(egui::Id::unique("reader-text-settings-modal")))
            .unwrap();
        let icon = actions[Icon::UserTheme.name()];
        assert!((icon.left() - panel.left() - 21.).abs() < 3.);
        assert!((actions["Evening"].left() - icon.right() - 6.).abs() < 3.);
        assert!(actions[Icon::Pencil.name()].right() < actions[Icon::Trash2.name()].left());
        assert!(!actions.contains_key("Rename") && !actions.contains_key("Delete"));
        click(&mut reader, Icon::Pencil.name());
        assert!(reader.panel.dialog == Some(Dialog::Name(Some(id), After::Stay)));
        check_name_dialog(&mut reader);
        assert!(!frame(&mut reader, vec![]).contains_key("Filter"));
        assert_eq!(reader.panel.name, "Evening");
        click(&mut reader, "Cancel");
        click(&mut reader, Icon::Trash2.name());
        assert!(reader.panel.dialog == Some(Dialog::Delete(id)));
        click(&mut reader, "Cancel");
        assert!(reader.panel.managing_themes && reader.panel.dialog.is_none());
        let choices = click(&mut reader, "Exit management");
        assert!(choices.contains_key("Standard") && !choices.contains_key("Save current settings"));
        assert!(!choices.contains_key(Icon::Pencil.name()));
        click(&mut reader, "Manage themes");
        click(&mut reader, Icon::Pencil.name());
        reader.panel.name = "Night".into();
        click(&mut reader, "OK");
        let renamed = apply_profiles(&mut reader);
        assert!(renamed.contains_key("Night") && renamed.contains_key("Exit management"));
        click(&mut reader, Icon::Trash2.name());
        click(&mut reader, "Delete");
        let remaining = apply_profiles(&mut reader);
        assert!(
            remaining.contains_key("Exit management")
                && remaining.contains_key("Show standard theme")
        );
        assert!(reader.panel.managing_themes && reader.panel.dialog.is_none());
        let fonts = click(&mut reader, "Fonts");
        assert!(fonts.contains_key("Font size"));
        assert!(!fonts.contains_key("Auto-hide cursor"));

        // Use an isolated cache and the actual modal hit targets, including
        // refocusing the panel and dismissing the first confirmation.
        assert!(
            rebook_app_core::environment::paths()
                .unwrap()
                .data
                .starts_with(std::env::temp_dir())
        );
        let cache =
            rebook_app_core::reading_cache::BookCache::open(&uuid::Uuid::new_v4().to_string())
                .unwrap();
        assert!(
            reader
                .semantic_source
                .reading_cache
                .set(cache.clone())
                .is_ok()
        );
        reader.reading_mode = ReadingMode::Classic;
        reader.configured_typesetting.mode = TypesettingMode::Book;
        reader.plugin_settings.semantic_layout.enabled = false;
        click(&mut reader, "Layout");
        assert!(reader.panel.tab == Tab::Layout);
        for (before, after) in [
            (TypesettingMode::Book, TypesettingMode::Unified),
            (TypesettingMode::Unified, TypesettingMode::Book),
        ] {
            reader.configured_typesetting.mode = before;
            Arc::make_mut(&mut reader.panel.profiles)
                .draft
                .typesetting
                .mode = before;
            let classic = click(&mut reader, "Use book formatting");
            assert!(!classic.contains_key("Focus style"));
            assert!(matches!(reader.take_settings_change_request(),
                Some(ReaderSettingsChange::Profiles(p)) if p.draft.typesetting.mode == after));
        }
        reader.configured_typesetting.mode = TypesettingMode::Book;
        click(&mut reader, "AI layout");
        assert!(matches!(reader.take_settings_change_request(),
            Some(ReaderSettingsChange::Profiles(p)) if p.draft.ai));
        click(&mut reader, "Delete cache");
        assert!(reader.panel.dialog.is_none() && reader.notice.take().is_some());
        assert_eq!(cache.ticket().generation(), 0);
        reader.semantic_source.install(
            0,
            crate::plugins::semantic_layout::empty_recognition(&section),
        );
        click(&mut reader, "Delete cache");
        let confirm = frame(&mut reader, vec![]);
        assert!(confirm.contains_key("Cancel") && confirm.contains_key("Delete"));
        assert!(confirm.keys().any(|text| text.contains("body translations")
            && text.contains("passage charts")
            && text.contains("The translated table of contents and glossary are kept")));
        click(&mut reader, "Cancel");
        assert!(reader.panel.dialog.is_none());
        assert!(reader.is_text_settings_open());
        assert_eq!(reader.cache_to_delete(), Some(0));
        assert!(!reader.auto_content_paused());
        click(&mut reader, "Delete cache");
        click(&mut reader, "Delete");
        assert!(reader.panel.dialog.is_none() && reader.deleting_cache());
        drop(runtime);
        assert_eq!(cache.ticket().generation(), 1);
    }
    fn switch_pdf(reader: &mut DesktopReader) {
        assert!(reader.toggle_pdf_ocr_view());
        let task = reader.pdf_ocr.original_task.take_pending().unwrap();
        let controller = task.payload.controller;
        controller.prepare_mode(task.payload.mode).unwrap();
        reader.complete_pdf_original(PdfOriginalTaskMessage {
            book_id: reader.book_id.clone(),
            controller,
            message: crate::async_task::TaskResult {
                id: task.id,
                result: Ok((task.payload.mode == PdfOcrViewMode::Reflow).then(|| {
                    Box::new(rebook_reader::PreparedReaderFonts::new(
                        crate::fonts::embedded_reader_fonts(),
                    ))
                })),
            },
        });
        assert_eq!(reader.pdf_ocr.mode, task.payload.mode, "{:?}", reader.error);
    }

    #[test]
    #[ignore = "requires TORTO_FIXED_BOOK and TORTO_PDF_ZOOM_BOOK, creates a temporary native text result"]
    fn local_fixed_and_pdf_layouts() {
        use crate::plugins::pdf_native;

        use SpreadMode::{Double, Scroll};
        let data = rebook_app_core::environment::paths().unwrap();
        assert!(data.data_local_dir().starts_with(std::env::temp_dir()));
        let store = crate::sync::SyncStore::open_at(
            data.data_local_dir().join("layout-test.sqlite3"),
            "layout-test",
        )
        .unwrap();
        let settings = crate::settings::SettingsFeature::new();
        let open = |env| {
            let path = std::path::PathBuf::from(std::env::var_os(env).unwrap());
            let fonts = if env == "TORTO_PDF_ZOOM_BOOK" {
                Arc::default()
            } else {
                crate::fonts::embedded_reader_fonts()
            };
            let mut reader = open_reader(
                &path,
                fonts,
                None,
                None,
                store.clone(),
            )
            .unwrap();
            reader.progress_store = None;
            reader.apply_global_settings(settings.applied());
            reader
        };

        let check_header = |reader: &mut DesktopReader, top: f32| {
            // Finish the mode switch's sidebar animation before varying only the header.
            reader.ui.sidebar_motion =
                super::super::Motion::settled(reader.ui.sidebar_motion.target);
            let ctx = egui::Context::default();
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1440.0, 852.0))),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(2.0);
            let mut canvas = None;
            for visibility in [0.0, 1.0, 0.0] {
                reader.ui.toolbar_motion = super::super::Motion::settled(visibility);
                let mut output = ctx.run_ui(input.clone(), |ui| {
                    let rect = reader.ui(ui, None, false).rect;
                    assert_eq!(ui.pixels_per_point(), 2.0);
                    assert_eq!(rect.top(), top);
                    assert_eq!(rect.bottom(), 852.0);
                    assert_eq!(rect, *canvas.get_or_insert(rect));
                });
                output.textures_delta.clear();
            }
        };
        let mut epub = open("TORTO_FIXED_BOOK");
        let pdf = open("TORTO_PDF_ZOOM_BOOK");
        let mut flow = open("TORTO_FLOW_BOOK");
        assert!(epub.fixed_canvas());
        assert!(flow.is_focus_mode());
        check_header(&mut epub, 28.0);
        check_header(&mut flow, 28.0);
        for reader in [&epub, &pdf] {
            assert_eq!(reader.reader.style().spread, Scroll);
            assert_eq!(
                reader.reader.style().typesetting.mode,
                TypesettingMode::Book
            );
        }
        let source = pdf.source.clone();
        pdf_native::generate(
            &pdf.source_path,
            source.book(),
            source.table_of_contents_origin(),
            &std::sync::atomic::AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap();
        pdf_native::select(&pdf.book_id, pdf_native::TextSource::Native).unwrap();
        pdf_native::set_mode(&pdf.book_id, PdfOcrViewMode::Original).unwrap();
        drop(pdf);

        let mut pdf = open("TORTO_PDF_ZOOM_BOOK");

        assert_eq!(pdf.active_font_count(), 0);
        switch_pdf(&mut pdf);
        assert_eq!(pdf.active_font_count(), 3);
        assert!(pdf.is_focus_mode());
        let mut global = settings.applied().clone();
        global.reading_mode = ReadingMode::Classic;
        global.spread = Double;
        global.typesetting.mode = TypesettingMode::Book;
        global.plugin_settings.semantic_layout.enabled = true;
        for reader in [&mut pdf, &mut epub, &mut flow] {
            reader.apply_global_settings(&global);
            check_header(reader, 44.0);
            assert_eq!(reader.reader.style().spread, Double);
            assert!(!reader.is_focus_mode());
            assert_eq!(
                reader.reader.style().typesetting.mode,
                TypesettingMode::Book
            );
        }
        switch_pdf(&mut pdf);
        assert!(!pdf.is_focus_mode());
        assert_eq!(pdf.reader.style().spread, Double);
        check_header(&mut pdf, 44.0);
        for spread in [SpreadMode::Single, Scroll] {
            global.spread = spread;
            for reader in [&mut pdf, &mut epub, &mut flow] {
                reader.apply_global_settings(&global);
                check_header(reader, if spread == Scroll { 28.0 } else { 44.0 });
            }
        }
    }
}
