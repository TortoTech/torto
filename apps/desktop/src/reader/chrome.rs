//! Device-local reader presentation preferences, independent of book metadata.
use crate::ui::ActionTipExt as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::preferences::ReadingMode;

pub(crate) const TOOLBAR_HEIGHT: f32 = 44.0;
pub(super) const TOOLBAR_RIGHT_PADDING: f32 = 12.0;
pub(super) const HEADER_EDGE_FADE_HEIGHT: f32 = 16.0;
const HEADER_SHADOW_HEIGHT: f32 = 6.0;

/// Only a scrolling canvas may pass under the header. Hovering must never
/// change the viewport used for pagination, selection or page zoom.
pub(super) fn content_top_inset(scroll: bool) -> f32 {
    if scroll { TOOLBAR_HEIGHT - HEADER_EDGE_FADE_HEIGHT } else { TOOLBAR_HEIGHT }
}

pub(crate) fn paint_header_shadow(
    painter: &egui::Painter,
    header: egui::Rect,
    paper: egui::Color32,
    opacity: f32,
) {
    if opacity <= 0.0 || !header.is_positive() {
        return;
    }
    let alpha = if paper.r() < 128 { 24.0 } else { 12.0 };
    let color = egui::Color32::from_black_alpha((alpha * opacity).round() as u8);
    if color.a() == 0 {
        return;
    }
    let offset = egui::vec2(0.0, HEADER_SHADOW_HEIGHT);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(header.left_bottom(), color);
    mesh.colored_vertex(header.right_bottom(), color);
    mesh.colored_vertex(header.right_bottom() + offset, egui::Color32::TRANSPARENT);
    mesh.colored_vertex(header.left_bottom() + offset, egui::Color32::TRANSPARENT);
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

pub(crate) const SIDEBAR_COVER_SIZE: [u32; 2] = [52, 74];
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 240.0;
pub(crate) const SIDEBAR_MAX_WIDTH: f32 = 420.0;
pub(crate) const MIN_READER_CONTENT_WIDTH: f32 = 200.0;
pub(crate) const SIDEBAR_CONTENT_RIGHT_PADDING: i8 = 8;

/// Apply the loading appearance to a scoped toolbar from its first frame.
/// Actions may remain usable (back, pin, contents), but share the same opacity.
/// Disabled children must not apply a second fade on top of this one.
pub(crate) fn dim_loading_controls(ui: &mut egui::Ui) {
    ui.multiply_opacity(ui.visuals().disabled_alpha());
    ui.visuals_mut().disabled_alpha = 1.0;
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PdfToolbarState {
    pub available: bool,
    pub mode: crate::plugins::PdfOcrViewMode,
}

impl Default for PdfToolbarState {
    fn default() -> Self {
        Self {
            available: false,
            mode: crate::plugins::PdfOcrViewMode::Original,
        }
    }
}

pub(crate) fn pdf_toolbar_control_count(format: Option<rebook_formats::BookFormat>) -> f32 {
    if format == Some(rebook_formats::BookFormat::Pdf) {
        2.0
    } else {
        0.0
    }
}

pub(crate) fn pdf_text_switch(
    ui: &mut egui::Ui,
    language: crate::preferences::AppLanguage,
    state: PdfToolbarState,
    ready: bool,
    switching: bool,
) -> egui::Response {
    let hint = if !ready {
        language.text(
            "正文加载后可切换阅读版式",
            "Reading view is available after the text loads",
        )
    } else if switching {
        language.text("正在切换阅读模式…", "Switching reading view…")
    } else {
        language.text("请先生成 PDF 文字", "Generate PDF text first")
    };
    ui.add_enabled_ui(ready && state.available && !switching, |ui| {
        crate::ui::selectable_icon_button(
            ui,
            crate::ui::Icon::Type,
            state.mode == crate::plugins::PdfOcrViewMode::Reflow,
        )
    })
    .inner
    .disabled_action_tip(hint)
    .action_tip(if state.mode == crate::plugins::PdfOcrViewMode::Reflow {
        language.text("切换到原始 PDF", "Show original PDF")
    } else {
        language.text("切换到文字版式", "Show text reflow")
    })
}

pub(crate) fn toc_row_height() -> f32 {
    (crate::ui::scaled_font_size(13.0) + 14.0).max(32.0)
}

pub(crate) struct TocRowAppearance<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
    pub selected: bool,
    pub keyboard_focused: bool,
}

pub(crate) enum TocRowAction {
    Toggle,
    Navigate,
}

pub(crate) fn toc_row(
    ui: &mut egui::Ui,
    row: TocRowAppearance<'_>,
    language: crate::preferences::AppLanguage,
) -> Option<TocRowAction> {
    use crate::ui::palette;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), toc_row_height()),
        egui::Sense::click(),
    );
    let mut response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = crate::ui::navigation_fill(&response, row.selected);
    if fill != egui::Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, 8.0, fill);
    }
    if row.keyboard_focused {
        ui.painter().rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(1.0, palette().muted.gamma_multiply(0.72)),
            egui::StrokeKind::Inside,
        );
    }
    let depth = u16::try_from(row.depth).unwrap_or(u16::MAX);
    let toggle_rect = egui::Rect::from_min_size(
        egui::pos2(
            rect.left() + 2.0 + f32::from(depth) * 12.0,
            rect.center().y - 13.0,
        ),
        egui::Vec2::splat(26.0),
    );
    let toggle = row.has_children
        && super::egui_view::toc_toggle_button(
            ui,
            toggle_rect.center(),
            row.id,
            row.expanded,
            language.text("折叠", "Collapse"),
            language.text("展开", "Expand"),
        );
    if super::egui_view::paint_toc_label(
        ui,
        super::egui_view::toc_label_rect(rect, toggle_rect),
        row.label,
    ) {
        response = response.on_hover_text(row.label);
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), row.label)
    });
    if toggle {
        Some(TocRowAction::Toggle)
    } else if response.clicked() {
        Some(TocRowAction::Navigate)
    } else {
        None
    }
}

pub(crate) fn sidebar_frame(floating: bool) -> egui::Frame {
    let margin = egui::Margin {
        top: ((super::egui_view::TOOLBAR_HEIGHT - super::egui_view::TOOLBAR_CONTROL_SIZE) / 2.0)
            as i8
            - i8::from(floating),
        right: 0,
        ..egui::Margin::same(8)
    };
    let frame = egui::Frame::new()
        .fill(crate::ui::palette().sidebar)
        .inner_margin(margin);
    if floating {
        frame.stroke(egui::Stroke::new(1.0, crate::ui::palette().border))
    } else {
        frame
    }
}

pub(crate) enum SidebarAction {
    TogglePin,
    Tab(super::SidebarTab),
}

/// Use the existing panel motion for fades; no independent timer or repaint loop.
pub(crate) fn header_opacity(progress: f32) -> f32 {
    let value = progress.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}

pub(crate) fn sidebar_toolbar(
    ui: &mut egui::Ui,
    language: crate::preferences::AppLanguage,
    mode: ReadingMode,
    pinned: bool,
    tab: super::SidebarTab,
    search: &crate::preferences::ShortcutBindings,
    reader_ready: bool,
    progress: f32,
) -> Option<SidebarAction> {
    use crate::ui::{Icon, icon_button, navigation_icon_button};
    let mut action = None;
    ui.horizontal(|ui| {
        ui.multiply_opacity(header_opacity(progress));
        if progress <= 0.001 { ui.set_invisible(); }
        #[cfg(target_os = "macos")]
        {
            let left = crate::app::window_chrome::left_edge(ui.ctx());
            let mut clip = ui.clip_rect();
            clip.min.x = clip.min.x.max(left);
            ui.set_clip_rect(clip);
            ui.add_space((left - ui.max_rect().left()).max(0.0));
        }
        if !reader_ready {
            dim_loading_controls(ui);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = crate::ui::TOOLBAR_GAP;
            if mode != ReadingMode::Focus
                && icon_button(ui, if pinned { Icon::Pin } else { Icon::PinOff })
                    .action_tip(if pinned {
                        language.text("取消固定", "Unpin sidebar")
                    } else {
                        language.text("固定侧栏", "Pin sidebar")
                    })
                    .clicked()
            {
                action = Some(SidebarAction::TogglePin);
            }
            for (target, icon, hint) in [
                (
                    super::SidebarTab::Toc,
                    Icon::ListTree,
                    language.text("目录", "Contents"),
                ),
                (
                    super::SidebarTab::Highlights,
                    Icon::MessageSquareText,
                    language.text("高亮与批注", "Highlights & notes"),
                ),
                (
                    super::SidebarTab::Search,
                    Icon::Search,
                    language.text("搜索", "Search"),
                ),
            ] {
                ui.add_enabled_ui(reader_ready || target == super::SidebarTab::Toc, |ui| {
                    if navigation_icon_button(ui, icon, tab == target)
                        .action_tip(if target == super::SidebarTab::Search {
                            crate::ui::ActionTip::shortcut(hint, search)
                        } else {
                            hint.into()
                        })
                        .disabled_action_tip(
                            language.text("正文加载后可使用", "Available after the text loads"),
                        )
                        .clicked()
                    {
                        action = Some(SidebarAction::Tab(target));
                    }
                });
            }
        });
    });
    action
}

pub(crate) fn sidebar_book_summary(
    ui: &mut egui::Ui,
    title: &str,
    authors: &[String],
    format: &str,
    texture: Option<&egui::TextureHandle>,
) {
    use crate::ui::palette;
    let size = egui::vec2(SIDEBAR_COVER_SIZE[0] as f32, SIDEBAR_COVER_SIZE[1] as f32);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        // Reserve the entire cover slot before decoding. Fitting the image
        // itself must never shrink this row and move the directory underneath.
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        if let Some(texture) = texture {
            let pixels = texture.size_vec2();
            let scale = (size.x / pixels.x.max(1.0)).min(size.y / pixels.y.max(1.0));
            ui.painter().image(
                texture.id(),
                egui::Rect::from_center_size(rect.center(), pixels * scale),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            ui.painter().rect_filled(rect, 5.0, palette().surface_muted);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format,
                egui::FontId::proportional(crate::ui::scaled_font_size(10.0)),
                palette().accent_text,
            );
        }
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width().max(1.0), size.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.label(egui::RichText::new(title).strong().color(palette().text))
                    .on_hover_text(title);
                if !authors.is_empty() {
                    ui.label(
                        egui::RichText::new(authors.join(" / "))
                            .size(crate::ui::scaled_font_size(12.0))
                            .color(palette().muted),
                    );
                }
            },
        );
    });
    ui.add_space(10.0);
}

/// Keep the menu inside the reading column. The window controls only take
/// space from that column when they extend past the docked assistant.
pub(crate) fn toolbar_menu_left(ctx: &egui::Context, content_right: f32) -> f32 {
    let caption_left = ctx.content_rect().right() - crate::app::window_chrome::reserve_width(ctx);
    content_right.min(caption_left) - crate::ui::ICON_BUTTON_SIZE - TOOLBAR_RIGHT_PADDING
}

pub(super) fn toolbar_popup_offset(right_inset: f32, progress: f32) -> egui::Vec2 {
    egui::vec2(-16.0 - right_inset, TOOLBAR_HEIGHT + progress * 8.0)
}

/// The opening shell and reader position their independently animated controls
/// from the same menu, including the two optional PDF actions.
pub(crate) struct ToolbarSlots {
    pub sidebar: f32,
    pub font: f32,
    pub selection: f32,
    pub extras: egui::Rect,
}

pub(crate) fn toolbar_slots(
    menu_left: f32,
    y: f32,
    focus: bool,
    pdf_controls: f32,
) -> ToolbarSlots {
    use crate::ui::{ICON_BUTTON_SIZE, TOOLBAR_GAP, TOOLBAR_STEP};
    let sidebar = menu_left - TOOLBAR_STEP;
    let font = sidebar - TOOLBAR_STEP;
    let selection = font - TOOLBAR_STEP;
    let right = if focus { font } else { selection };
    let width = (1.0 + pdf_controls) * TOOLBAR_STEP;
    let extras = egui::Rect::from_min_size(
        egui::pos2(right - width, y),
        egui::vec2(width - TOOLBAR_GAP, ICON_BUTTON_SIZE),
    );
    ToolbarSlots { sidebar, font, selection, extras }
}

/// Resolve a loading header without parsing or laying out chapter content.
/// Prefer an exact anchor, then the chapter entry for the same document.
pub(crate) fn toc_label_for_href<'a>(
    entries: &'a [rebook_publication::TocEntry],
    href: &rebook_publication::PublicationUrl,
) -> Option<&'a str> {
    rebook_publication::toc_entry_for_href(entries, href, rebook_publication::TocMatch::ExactOrChapter)
        .map(|entry| entry.label.as_str())
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SidebarState {
    pub open: bool,
    pub pinned: bool,
    pub width: f32,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self {
            open: true,
            pinned: true,
            width: super::egui_view::SIDEBAR_WIDTH,
        }
    }
}

impl SidebarState {
    pub fn for_mode(self, mode: ReadingMode) -> Self {
        if mode == ReadingMode::Classic {
            self
        } else {
            Self {
                open: false,
                pinned: false,
                ..self
            }
        }
    }

    pub fn constrained(self, viewport_width: f32) -> Self {
        let width = if self.width.is_finite() {
            self.width
        } else {
            Self::default().width
        };
        Self {
            width: width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH).min(if self.open && self.pinned {
                (viewport_width - MIN_READER_CONTENT_WIDTH).max(1.0)
            } else {
                viewport_width.max(1.0)
            }),
            ..self
        }
    }

    pub fn reserved_width(self, mode: ReadingMode) -> f32 {
        if mode == ReadingMode::Classic && self.open && self.pinned {
            self.width
        } else {
            0.0
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadingTab {
    Theme,
    Fonts,
    Colors,
    #[default]
    #[serde(other)]
    Layout,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
struct StoredChrome {
    classic_sidebar: SidebarState,
    reading_tab: ReadingTab,
}

#[derive(Default)]
pub(crate) struct ReaderUiPreferences {
    state: StoredChrome,
    path: Option<PathBuf>,
    pending: bool,
    writer: Option<tokio::sync::watch::Sender<StoredChrome>>,
}

impl ReaderUiPreferences {
    pub fn load() -> Self {
        let path =
            crate::smoke::project_dirs().map(|dirs| dirs.config_dir().join("reader-ui.json"));
        Self::load_from(path)
    }

    fn load_from(path: Option<PathBuf>) -> Self {
        let state = path
            .as_ref()
            .and_then(|path| match std::fs::read(path) {
                Ok(bytes) => match serde_json::from_slice::<StoredChrome>(&bytes) {
                    Ok(mut stored) => {
                        stored.classic_sidebar = stored.classic_sidebar.constrained(f32::MAX);
                        Some(stored)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to load reader UI preferences");
                        None
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    tracing::warn!(%error, "failed to read reader UI preferences");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            state,
            path,
            ..Default::default()
        }
    }

    pub fn classic(&self) -> SidebarState {
        self.state.classic_sidebar
    }

    pub fn reading_tab(&self) -> ReadingTab {
        self.state.reading_tab
    }

    pub fn remember_tab(&mut self, tab: ReadingTab) {
        if self.state.reading_tab != tab {
            self.state.reading_tab = tab;
            self.pending = true;
        }
    }

    pub fn remember_sidebar(&mut self, state: SidebarState) {
        let state = state.constrained(f32::MAX);
        if self.state.classic_sidebar != state {
            self.state.classic_sidebar = state;
            self.pending = true;
        }
    }

    pub fn spawn_pending(&mut self, runtime: &tokio::runtime::Runtime) {
        if !std::mem::take(&mut self.pending) {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        if let Some(writer) = &self.writer {
            writer.send_replace(self.state);
            return;
        }
        // One latest-value slot and one serial writer: rapid changes cannot queue
        // unbounded writes or let an older write overwrite the latest preference.
        let (sender, mut receiver) = tokio::sync::watch::channel(self.state);
        self.writer = Some(sender);
        runtime.spawn(async move {
            loop {
                let state = *receiver.borrow_and_update();
                let path = path.clone();
                let result = tokio::task::spawn_blocking(move || {
                    crate::persistence::write_json_atomic(&path, &state)
                })
                .await;
                if !matches!(result, Ok(Ok(()))) {
                    tracing::warn!(?result, "failed to save reader UI preferences");
                }
                if receiver.changed().await.is_err() {
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_actions_keep_two_point_gaps_in_classic_focus_and_pdf() {
        for focus in [false, true] {
            for pdf in [0.0, 2.0] {
                let slots = toolbar_slots(850.0, 6.0, focus, pdf);
                assert_eq!(850.0 - slots.sidebar, 34.0);
                assert_eq!(slots.sidebar - slots.font, 34.0);
                assert_eq!(slots.font - slots.selection, 34.0);
                let next = if focus { slots.font } else { slots.selection };
                assert_eq!(next - slots.extras.right(), 2.0);
                assert_eq!(slots.extras.width(), 32.0 + 34.0 * pdf);
                assert_eq!(slots.extras.center().y, 22.0);
            }
        }
    }

    #[test]
    fn loading_title_uses_the_selected_anchor_or_its_chapter_and_never_another_document() {
        use rebook_publication::{PublicationUrl, TocEntry};
        let child = TocEntry {
            label: "Skin types".into(),
            href: Some(PublicationUrl::parse("beauty.xhtml#skin").unwrap()),
            children: vec![],
        };
        let entries = vec![TocEntry {
            label: "Skincare".into(),
            href: Some(PublicationUrl::parse("beauty.xhtml").unwrap()),
            children: vec![child],
        }];
        for (href, expected) in [
            ("beauty.xhtml#skin", Some("Skin types")),
            ("beauty.xhtml#paragraph-12", Some("Skincare")),
            ("beauty.xhtml", Some("Skincare")),
            ("another.xhtml", None),
        ] {
            assert_eq!(
                toc_label_for_href(&entries, &PublicationUrl::parse(href).unwrap()),
                expected
            );
        }
        assert_eq!(
            toc_label_for_href(
                &entries[0].children,
                &PublicationUrl::parse("beauty.xhtml").unwrap()
            ),
            None,
            "the first anchor cannot stand in for an unknown reading position",
        );
    }

    #[test]
    fn focus_visibility_is_temporary_and_classic_geometry_follows_saved_state() {
        let classic = SidebarState {
            open: false,
            pinned: true,
            width: 310.0,
        };
        assert_eq!(classic.for_mode(ReadingMode::Classic), classic);
        let focus = SidebarState::default().for_mode(ReadingMode::Focus);
        assert!(!focus.open && !focus.pinned);
        assert_eq!(classic.reserved_width(ReadingMode::Classic), 0.0);
        assert_eq!(
            SidebarState {
                open: true,
                ..classic
            }
            .reserved_width(ReadingMode::Classic),
            310.0
        );
        assert_eq!(
            SidebarState {
                open: true,
                ..focus
            }
            .reserved_width(ReadingMode::Focus),
            0.0
        );
        assert_eq!(SidebarState::default().constrained(350.0).width, 150.0);
        assert_eq!(
            serde_json::from_str::<StoredChrome>("{}")
                .unwrap()
                .classic_sidebar,
            SidebarState::default()
        );
    }

    #[test]
    fn old_or_unknown_reading_tab_preserves_sidebar_and_defaults_to_layout() {
        for json in [
            r#"{"classic_sidebar":{"width":310}}"#,
            r#"{"classic_sidebar":{"width":310},"reading_tab":"unknown"}"#,
        ] {
            let state: StoredChrome = serde_json::from_str(json).unwrap();
            assert_eq!(state.classic_sidebar.width, 310.);
            assert_eq!(state.reading_tab, ReadingTab::Layout);
        }
    }

    #[test]
    fn background_writer_saves_latest_state_across_reopen() {
        let path = std::env::temp_dir().join(format!("reader-ui-{}.json", uuid::Uuid::new_v4()));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut preferences = ReaderUiPreferences {
            path: Some(path.clone()),
            ..Default::default()
        };
        for (width, tab) in [
            (260., ReadingTab::Theme),
            (280., ReadingTab::Fonts),
            (320., ReadingTab::Colors),
        ] {
            preferences.remember_tab(tab);
            preferences.spawn_pending(&runtime);
            preferences.remember_sidebar(SidebarState {
                open: false,
                pinned: false,
                width,
            });
            preferences.spawn_pending(&runtime);
        }
        let expected = preferences.classic();
        let sender = preferences.writer.take().unwrap();
        drop(sender);
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if std::fs::read(&path)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<StoredChrome>(&bytes).ok())
                        .is_some_and(|stored| {
                            stored.classic_sidebar == expected && stored.reading_tab == ReadingTab::Colors
                        })
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        });
        let mut reopened = ReaderUiPreferences::load_from(Some(path.clone()));
        assert_eq!(reopened.classic(), expected);
        assert_eq!(reopened.reading_tab(), ReadingTab::Colors);
        reopened.remember_tab(ReadingTab::Colors);
        assert!(!reopened.pending);
        std::fs::remove_file(path).unwrap();
    }
}
