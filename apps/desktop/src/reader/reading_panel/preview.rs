//! Compare the saved profile with its working copy. Never infer preferences
//! from the open book: fixed pages and focus mode override the rendered layout.
use super::{After, Dialog, Themes};
use crate::preferences::{AppLanguage, FocusStyle, ReaderTheme, ReadingMode, themes::Values};
use crate::ui::{self, ActionTipExt, Icon, palette};
use egui::{Label, RichText, Ui};
use rebook_layout::{SpreadMode, TypesettingMode};
use rebook_publication::WritingSystem;
use std::sync::Arc;

pub(super) enum Sync {
    Current,
    Updated,
    Obsolete,
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Update,
    Copy,
    Discard,
    Cancel,
}

pub(super) struct Preview {
    snapshot: Arc<Themes>,
    table: Option<(AppLanguage, Vec<Group>)>,
    all: bool,
    updated: bool,
    reset_scroll: bool,
}

impl Preview {
    pub(super) fn new(snapshot: Arc<Themes>) -> Self {
        Self { snapshot, table: None, all: false, updated: false, reset_scroll: true }
    }

    // Reader windows share one settings controller. It publishes a new Arc
    // before the next window's UI runs, even for changes to unrelated themes.
    pub(super) fn sync(&mut self, profiles: &Arc<Themes>, after: After) -> Sync {
        if Arc::ptr_eq(&self.snapshot, profiles) {
            return Sync::Current;
        }
        if self.snapshot.selected != profiles.selected || !has_changes(profiles) {
            return Sync::Obsolete;
        }
        let mut changed = self.snapshot.selected_theme() != profiles.selected_theme()
            || self.snapshot.draft != profiles.draft;
        if let After::Switch(id) | After::Delete(id) = after {
            let Some(target) = profiles.list.iter().find(|t| t.id == id) else {
                return Sync::Obsolete;
            };
            changed |= self.snapshot.list.iter().find(|t| t.id == id) != Some(target);
        }
        self.snapshot = profiles.clone();
        if changed {
            self.table = None;
            self.updated = true;
            self.reset_scroll = true;
            Sync::Updated
        } else {
            Sync::Current
        }
    }

    pub(super) fn heading(&self, ui: &mut Ui, l: AppLanguage, dialog: Dialog) {
        let name = |id| {
            if id == 0 {
                l.text("标准", "Standard")
            } else {
                self.snapshot.list.iter().find(|t| t.id == id).map_or("", |t| t.name.as_str())
            }
        };
        let source = name(self.snapshot.selected);
        let title = match dialog {
            Dialog::Name(..) => l.text("保存新主题", "Save new theme"),
            Dialog::Changes(After::Stay) => l.text("更新主题「{theme}」", "Update “{theme}”"),
            _ => l.text("「{theme}」有未保存的修改", "Unsaved changes to “{theme}”"),
        };
        ui.add(Label::new(RichText::new(title.replace("{theme}", source)).heading()).truncate());
        let mut context = Vec::new();
        if matches!(dialog, Dialog::Name(..)) {
            context.push(l.text("基于「{theme}」", "Based on “{theme}”").replace("{theme}", source));
        }
        if let Some(After::Switch(id)) = dialog.preview_action() {
            context.push(l.text("切换至「{theme}」", "Switch to “{theme}”").replace("{theme}", name(id)));
        }
        if !context.is_empty() {
            ui.add(Label::new(RichText::new(context.join("  →  ")).color(palette().muted)).truncate());
        }
        if self.updated {
            ui.label(l.text(
                "其他窗口修改了主题，预览已更新，请重新确认。",
                "Another window changed the theme. Review the updated preview.",
            ));
        }
    }

    pub(super) fn changes(&mut self, ui: &mut Ui, l: AppLanguage, after: After) -> Option<Action> {
        self.heading(ui, l, Dialog::Changes(after));
        // The built-in theme and a theme pending deletion can only be copied.
        let can_update = self.snapshot.selected != 0 && !matches!(after, After::Delete(_));
        let stay = after == After::Stay;
        let actions = |ui: &mut Ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 32.),
                egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true),
                |ui| {
                    let save = if stay { l.text("更新", "Update") } else { l.text("保存", "Save") };
                    let mut action = None;
                    for (kind, label, primary, visible) in [
                        (Action::Update, save, true, can_update),
                        (Action::Copy, l.text("另存为", "Save as"), !can_update, true),
                        (Action::Discard, l.text("不保存", "Discard"), false, !stay),
                        (Action::Cancel, l.text("取消", "Cancel"), false, true),
                    ] {
                        if visible && ui::dialog_action_button(ui, label, primary).clicked() {
                            action = Some(kind);
                        }
                    }
                    action
                },
            )
        };
        // The localized actions may wrap. Measure them before bounding the scroll area.
        let mut measure =
            ui.new_child(egui::UiBuilder::new().id_salt("measure-actions").invisible().sizing_pass());
        let height = actions(&mut measure).response.rect.height();
        self.show(ui, l, height);
        actions(ui).inner
    }

    pub(super) fn show(&mut self, ui: &mut Ui, l: AppLanguage, footer_height: f32) {
        let Some(source) = self.snapshot.selected_theme() else { return };
        if self.table.as_ref().is_some_and(|(lang, _)| *lang != l.resolved()) {
            self.table = None;
        }
        let (_, groups) = self.table.get_or_insert_with(|| {
            (l.resolved(), compare(ui.ctx(), l, &source.values, &self.snapshot.draft))
        });
        // Keep the column labels and actions visible when the list scrolls.
        let footer = footer_height + ui.spacing().item_spacing.y;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::splat(9.);
            let previous = self.all;
            header(ui, l, &mut self.all);
            self.reset_scroll |= previous != self.all;
            ui.separator();
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("theme-preview")
                .max_height((ui.available_height() - footer).max(40.))
                .min_scrolled_height(0.)
                .auto_shrink([false, true]);
            if std::mem::take(&mut self.reset_scroll) {
                scroll = scroll.vertical_scroll_offset(0.);
            }
            scroll.show(ui, |ui| {
                for (index, group) in groups.iter().enumerate() {
                    if self.all {
                        if index > 0 {
                            ui.add_space(10.);
                        }
                        ui.label(
                            RichText::new(group.title)
                                .color(palette().muted)
                                .font(ui::InterfaceWeight::Medium.font(ui.ctx(), ui::interface_size(12.))),
                        );
                    }
                    for r in &group.rows {
                        if self.all || r.changed {
                            let p = palette();
                            let ink = if self.all && r.changed { p.error_text } else { p.text };
                            cells(
                                ui,
                                [r.label, &r.saved, &r.current],
                                [ink, p.muted, if r.changed { ink } else { p.muted }],
                            );
                        }
                    }
                }
            });
        });
    }
}

fn header(ui: &mut Ui, l: AppLanguage, all: &mut bool) {
    let popup_id = ui.make_persistent_id("theme-preview-filter");
    let active = !*all || egui::Popup::is_id_open(ui.ctx(), popup_id);
    let button = ui
        .columns_const(|[_, before, after]| {
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            let size = egui::vec2(before.available_width(), ui::ICON_BUTTON_SIZE);
            let label = |text| Label::new(RichText::new(text).color(palette().muted)).truncate();
            before.allocate_ui_with_layout(size, layout, |ui| {
                ui.add(label(l.text("修改前", "Before")));
            });
            after
                .allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let button = ui::navigation_icon_button(ui, Icon::ListFilter, active);
                    ui.with_layout(layout, |ui| ui.add(label(l.text("修改后", "After"))));
                    button
                })
                .inner
        })
        .action_tip(l.text("筛选", "Filter"));
    let popup = egui::Popup::menu(&button)
        .id(popup_id)
        .align(egui::emath::RectAlign::BOTTOM_END)
        .gap(5.)
        .frame(ui::popup_frame(ui.style(), 1.));
    popup.show(|ui| {
        let options = [(true, l.text("全部", "All")), (false, l.text("修改", "Modified"))];
        let font = egui::TextStyle::Body.resolve(ui.style());
        let width = options
            .iter()
            .map(|(_, text)| {
                ui.painter().layout_no_wrap((*text).into(), font.clone(), palette().text).size().x + 46.
            })
            .fold(120_f32, f32::max);
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 2.;
        for (value, text) in options {
            let check = (*all == value).then_some(Icon::Check);
            let row = ui::navigation_row(ui, None, text, false, check, palette().text);
            row.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::MenuItemRadio, ui.is_enabled(), *all == value, text)
            });
            if row.clicked() {
                *all = value;
                ui.close();
            }
        }
    });
    let expanded = egui::Popup::is_id_open(ui.ctx(), popup_id);
    ui.ctx().accesskit_node_builder(button.id, |node| {
        node.set_label(l.text("筛选", "Filter"));
        node.set_has_popup(egui::accesskit::HasPopup::Menu);
        node.set_expanded(expanded);
    });
}

fn cells(ui: &mut Ui, values: [&str; 3], colors: [egui::Color32; 3]) {
    ui.columns_const(|cols: &mut [Ui; 3]| {
        for ((col, text), color) in cols.iter_mut().zip(values).zip(colors) {
            if !text.is_empty() {
                col.add(Label::new(RichText::new(text).color(color)).truncate());
            }
        }
    });
}

struct Group {
    title: &'static str,
    rows: Vec<Field>,
}
struct Field {
    label: &'static str,
    saved: String,
    current: String,
    changed: bool,
}

fn field<T: PartialEq>(label: &'static str, old: T, new: T, format: impl Fn(T) -> String) -> Field {
    Field { label, changed: old != new, saved: format(old), current: format(new) }
}

#[derive(PartialEq)]
enum Turning {
    Focus,
    Columns,
    Scroll,
}

// Only controls exposed by the desktop reading panel belong in the comparison.
// The theme is global, so keep choices available in different modes and book languages.
#[derive(PartialEq)]
struct Editable<'a> {
    turning: Turning,
    columns: u8,
    focus: FocusStyle,
    book: bool,
    ai: bool,
    size: f32,
    cjk: &'a str,
    latin: &'a str,
    latin_in_cjk: Option<&'a str>,
    cjk_in_latin: Option<&'a str>,
    code: &'a str,
    brightness: u8,
    paper: ReaderTheme,
}

impl<'a> From<&'a Values> for Editable<'a> {
    fn from(v: &'a Values) -> Self {
        let fonts = &v.typography;
        Self {
            turning: match v.mode {
                ReadingMode::Focus => Turning::Focus,
                ReadingMode::Classic if v.scrolling() => Turning::Scroll,
                ReadingMode::Classic => Turning::Columns,
            },
            columns: if v.paginated_spread() == SpreadMode::Single { 1 } else { 2 },
            focus: v.focus,
            book: v.typesetting.mode == TypesettingMode::Book,
            ai: v.ai,
            size: fonts.font_size,
            cjk: &fonts.default_cjk_font,
            latin: fonts.selected_families(WritingSystem::Latin)[1],
            latin_in_cjk: fonts.cjk_default_font.as_ref().map(|choice| choice.family.as_str()),
            cjk_in_latin: fonts.latin_cjk_font.as_deref(),
            code: &fonts.monospace_font,
            brightness: v.brightness,
            paper: v.paper,
        }
    }
}

pub(super) fn has_changes(themes: &Themes) -> bool {
    themes.selected_theme().is_some_and(|t| Editable::from(&t.values) != Editable::from(&themes.draft))
}

fn compare(ctx: &egui::Context, l: AppLanguage, old: &Values, new: &Values) -> Vec<Group> {
    let old = Editable::from(old);
    let new = Editable::from(new);
    let toggle = |on| if on { l.text("开启", "On") } else { l.text("关闭", "Off") }.to_owned();
    let layout = vec![
        field(l.text("翻页模式", "Page turning"), old.turning, new.turning, |m| {
            match m {
                Turning::Focus => l.text("专注", "Focus"),
                Turning::Columns => l.text("分栏", "Columns"),
                Turning::Scroll => l.text("滑动", "Scroll"),
            }
            .to_owned()
        }),
        field(l.text("分栏数", "Column count"), old.columns, new.columns, |n| n.to_string()),
        field(l.text("聚焦样式", "Focus style"), old.focus, new.focus, |s| {
            match s {
                FocusStyle::SurroundingDim => l.text("周边淡化", "Dim surroundings"),
                FocusStyle::BackgroundHighlight => l.text("背景高亮", "Highlight"),
            }
            .to_owned()
        }),
        field(l.text("使用书籍排版", "Use book formatting"), old.book, new.book, toggle),
        field(l.text("AI 排版", "AI layout"), old.ai, new.ai, toggle),
    ];

    let font = |family: &str| {
        if crate::fonts::is_custom_font_id(family) {
            let name = crate::fonts::custom_cjk_families(ctx)
                .into_iter()
                .chain(crate::fonts::custom_latin_families(ctx))
                .find(|(id, _)| id == family);
            return name.map_or_else(|| l.text("字体不可用", "Font unavailable").into(), |(_, label)| label);
        }
        crate::fonts::catalog::display_name(family).to_string()
    };
    let fonts = vec![
        field(l.text("字号", "Font size"), old.size, new.size, |n| n.to_string()),
        field(l.text("中日韩书籍的主要字体", "CJK primary font"), old.cjk, new.cjk, font),
        field(
            l.text("中日韩书籍的拉丁字体", "Latin in CJK books"),
            old.latin_in_cjk,
            new.latin_in_cjk,
            |c| c.map_or_else(|| l.text("跟随其他语言字体", "Use other-language font").into(), font),
        ),
        field(l.text("其他书籍的主要字体", "Other-language primary font"), old.latin, new.latin, font),
        field(
            l.text("其他书籍的中日韩字体", "CJK in other books"),
            old.cjk_in_latin,
            new.cjk_in_latin,
            |c| c.map_or_else(|| l.text("跟随中日韩主要字体", "Use CJK primary font").into(), font),
        ),
        field(l.text("代码字体", "Code font"), old.code, new.code, font),
    ];
    let colors = vec![
        field(l.text("亮度", "Brightness"), old.brightness, new.brightness, |n| format!("{n}%")),
        field(l.text("背景色", "Background"), old.paper, new.paper, |t| {
            if t.is_dark() { l.text("深色", "Dark") } else { l.text("浅色", "Light") }.to_owned()
        }),
    ];
    vec![
        Group { title: l.text("布局", "Layout"), rows: layout },
        Group { title: l.text("字体", "Fonts"), rows: fonts },
        Group { title: l.text("配色", "Colors"), rows: colors },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_stored_layout_including_remembered_count_and_font_selection() {
        let mut themes = Themes::default();
        themes.add("Evening".into());
        let saved = themes.selected_theme().unwrap().values.clone();
        let draft = &mut themes.draft;
        draft.set_spread(SpreadMode::Single);
        draft.set_spread(SpreadMode::Scroll);
        draft.mode = ReadingMode::Classic;
        draft.typography.default_font = rebook_layout::ReaderDefaultFont::Other;
        draft.typography.other_font = "My font".into();
        draft.typesetting.body_line_height = 1.8;
        draft.ai = !saved.ai;
        let groups = compare(&egui::Context::default(), AppLanguage::English, &saved, draft);
        let changes: Vec<_> = groups.iter().flat_map(|g| &g.rows).filter(|r| r.changed).collect();
        assert_eq!(changes.len(), 4);
        let pair = |name| {
            let r = changes.iter().find(|r| r.label == name).unwrap();
            (r.saved.as_str(), r.current.as_str())
        };
        assert_eq!(pair("Page turning"), ("Focus", "Scroll"));
        assert_eq!(pair("Column count"), ("2", "1"));
        assert_eq!(pair("Other-language primary font").1, "My font");
        assert_eq!(pair("AI layout"), ("Off", "On"));
    }

    #[test]
    fn only_panel_controls_appear_or_trigger_save_even_with_legacy_settings() {
        let mut themes = Themes::default();
        let draft = &mut themes.draft;
        draft.set_spread(SpreadMode::Scroll);
        draft.typesetting.quote_style = rebook_layout::QuoteStyle::Filled;
        draft.typesetting.body_line_height = 1.8;
        draft.typesetting.fit_block_images = true;
        draft.typography.minimum_font_size = 10.;
        draft.typography.font_weight = 700;
        draft.typography.sans_serif_font = "Unused face".into();
        assert!(themes.dirty());
        assert!(!has_changes(&themes));

        themes.draft.brightness = 75;
        assert!(has_changes(&themes));
        let saved = &themes.selected_theme().unwrap().values;
        let groups = compare(&egui::Context::default(), AppLanguage::English, saved, &themes.draft);
        let fields: Vec<_> = groups.iter().flat_map(|g| &g.rows).collect();
        assert_eq!(
            fields.iter().map(|r| r.label).collect::<Vec<_>>(),
            [
                "Page turning",
                "Column count",
                "Focus style",
                "Use book formatting",
                "AI layout",
                "Font size",
                "CJK primary font",
                "Latin in CJK books",
                "Other-language primary font",
                "CJK in other books",
                "Code font",
                "Brightness",
                "Background",
            ]
        );
        assert_eq!(fields.iter().filter(|r| r.changed).map(|r| r.label).collect::<Vec<_>>(), ["Brightness"]);
    }

    #[test]
    fn only_all_settings_highlights_changes_and_spaces_groups() {
        let ctx = egui::Context::default();
        let mut t = Themes::default();
        t.draft.mode = ReadingMode::Classic;
        t.draft.brightness = 75;
        t.draft.paper = ReaderTheme::Dark;
        let mut preview = Preview::new(Arc::new(t));
        for all in [false, true] {
            preview.all = all;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(498.);
                preview.show(ui, AppLanguage::English, 32.);
            });
            out.textures_delta.clear();
            let color = |label: &str| {
                out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.galley.job.sections[0].format.color)
                    }
                    _ => None,
                })
            };
            let p = palette();
            let changed = if all { p.error_text } else { p.text };
            assert_eq!(color("Setting"), None);
            assert_eq!(color("Before"), Some(p.muted));
            assert_eq!(color("After"), Some(p.muted));
            assert_eq!(color("Page turning"), Some(changed));
            assert_eq!(color("Focus"), Some(p.muted));
            assert_eq!(color("Columns"), Some(changed));
            assert_eq!(color("Column count"), all.then_some(p.text));
            for title in ["Layout", "Fonts", "Colors"] {
                assert_eq!(color(title), all.then_some(p.muted));
            }
            let y = |label: &str| {
                out.shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos.y),
                        _ => None,
                    })
                    .unwrap()
            };
            let row = y("Background") - y("Brightness");
            if all {
                assert!((y("Fonts") - y("AI layout") - row - 10.).abs() < 1.);
                assert!((y("Colors") - y("Code font") - row - 10.).abs() < 1.);
            } else {
                assert!((y("Brightness") - y("Page turning") - row).abs() < 1.);
            }
        }
    }

    #[test]
    fn preview_and_wrapped_actions_fit_the_smallest_reader_and_settle() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            reader.language,
            runtime.handle(),
        );
        // Stress wrapping without changing the process-wide font preference.
        ctx.all_styles_mut(|style| {
            for font in style.text_styles.values_mut() {
                font.size = 24.;
            }
        });
        let mut t = Themes::default();
        t.add("A long reading theme name that has to be truncated".into());
        t.draft.brightness = 75;
        reader.panel.profiles = Arc::new(t);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720., 520.));
        let mut time = 0.;
        for language in rebook_app_core::preferences::LANGUAGES {
            reader.language = language;
            let dialog = Dialog::Changes(After::Switch(0));
            reader.panel.open(dialog);
            // Exercise the taller, unfiltered table and wrapped actions.
            reader.panel.preview.as_mut().unwrap().all = true;
            for i in 0..10 {
                time += 0.2;
                let mut result = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
                    |_| reader.reading_dialog(&ctx, dialog),
                );
                result.textures_delta.clear();
                if i == 9 {
                    let rect = ctx.memory(|m| m.area_rect(egui::Id::unique("reader-theme-action"))).unwrap();
                    assert!(screen.contains_rect(rect), "{language:?}: {rect:?}");
                    assert_eq!(
                        result.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                        std::time::Duration::MAX
                    );
                    for label in [
                        language.text("取消", "Cancel"),
                        language.text("保存", "Save"),
                        language.text("另存为", "Save as"),
                        language.text("不保存", "Discard"),
                    ] {
                        assert!(
                            result.shapes.iter().any(|s| matches!(&s.shape,
                            egui::Shape::Text(t) if t.galley.text()==label
                                && s.clip_rect.contains_rect(t.visual_bounding_rect())
                                && rect.contains_rect(t.visual_bounding_rect()))),
                            "{language:?}: {label}"
                        );
                    }
                }
            }
            reader.panel.dismiss();
            assert!(reader.panel.preview.is_none());
        }
    }

    #[test]
    fn stale_preview_cannot_overwrite_another_theme_or_switch_to_a_removed_one() {
        let mut profiles = Arc::new(Themes::default());
        let p = Arc::make_mut(&mut profiles);
        p.add("Evening".into());
        let target = p.selected;
        p.add("Morning".into());
        p.draft.brightness = 75;
        let mut preview = Preview::new(profiles.clone());
        Arc::make_mut(&mut profiles).hide_standard = true;
        assert!(matches!(preview.sync(&profiles, After::Stay), Sync::Current));
        Arc::make_mut(&mut profiles).remove(target);
        assert!(matches!(preview.sync(&profiles, After::Switch(target)), Sync::Obsolete));
        Arc::make_mut(&mut profiles).select(0);
        Arc::make_mut(&mut profiles).draft.brightness = 80;
        assert!(matches!(preview.sync(&profiles, After::Stay), Sync::Obsolete));
    }
}
