//! Shared window chrome and page layout for the library and statistics.
use super::*;
use crate::app::window_chrome;
use crate::ui::{interface_size, visually_centered_text_y};
use egui::{FontId, Rect, Response, Sense, Ui, UiBuilder, pos2, vec2};

pub(super) const SIDEBAR_WIDTH: f32 = 242.0;
const OVERLAY_BREAKPOINT: f32 = 810.0;
const SECTION_GAP: f32 = 30.0;

impl ShelfState {
    pub(super) fn enter_filter(&mut self, filter: ShelfFilter) {
        self.active_filter = filter;
        self.restore_scroll = true;
        self.focus_selected_book = false;
    }

    pub(super) fn scroll_offset(&self) -> f32 {
        self.scroll_offsets
            .get(&self.active_filter)
            .map_or(0., |offsets| offsets[usize::from(self.list_view)])
    }

    pub(super) fn remember_scroll(&mut self, offset: f32) {
        let view = usize::from(self.list_view);
        if let Some(offsets) = self.scroll_offsets.get_mut(&self.active_filter) {
            offsets[view] = offset;
        } else if offset > 0. {
            let mut offsets = [0.; 2];
            offsets[view] = offset;
            self.scroll_offsets.insert(self.active_filter.clone(), offsets);
        }
    }

    pub(super) fn sidebar_visible(&self, narrow: bool) -> bool {
        if narrow {
            self.overlay_open
        } else {
            self.sidebar_expanded
        }
    }

    pub(super) fn toggle_sidebar(&mut self, narrow: bool) {
        if narrow {
            self.overlay_open = !self.overlay_open;
        } else {
            self.sidebar_expanded = !self.sidebar_expanded;
        }
    }

    fn title(&self, language: AppLanguage, statistics: bool) -> &str {
        if statistics {
            return language.text("统计", "Statistics");
        }
        match &self.active_filter {
            ShelfFilter::All => language.text("书架", "Library"),
            ShelfFilter::ToRead => language.text("待读", "To Read"),
            ShelfFilter::Finished => language.text("已读完", "Finished"),
            ShelfFilter::Group(id) => self
                .groups
                .iter()
                .find(|group| group.id == *id)
                .map_or(language.text("分组", "Group"), |group| {
                    group.name.as_str()
                }),
        }
    }
}

pub(super) fn row_height() -> f32 {
    interface_size(14.0).max(14.0) + 16.0
}

// The title and the first navigation item have the same vertical center.
pub(super) fn title_center_y() -> f32 {
    46.0 + row_height() / 2.0
}

pub(super) fn strong_font(size: f32) -> FontId {
    FontId::new(
        interface_size(size),
        egui::FontFamily::Name(egui_commonmark_backend::STRONG_FONT_FAMILY.into()),
    )
}

pub(super) fn label(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> bool {
    let galley = ui.painter().layout_job(single_line_card_text_job(
        text.to_owned(),
        font,
        color,
        rect.width().max(1.0),
    ));
    let clipped = galley.elided;
    let y = visually_centered_text_y(rect.center().y, &galley);
    ui.painter()
        .with_clip_rect(rect)
        .galley(pos2(rect.left(), y), galley, color);
    clipped
}

pub(super) fn child(ui: &mut Ui, id: &'static str, rect: Rect) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect));
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    child
}

fn drawer_progress(ctx: &egui::Context, expanded: bool, overlay: bool) -> f32 {
    ctx.animate_bool_with_time_and_easing(
        egui::Id::unique("shelf-drawer-slide").with(overlay),
        expanded,
        0.15,
        egui::emath::easing::quadratic_in_out,
    )
}

impl ShelfFeature {
    pub(super) fn shelf_layout(&mut self, root: &mut Ui, blocked: bool) {
        let narrow = root.available_width() <= OVERLAY_BREAKPOINT;
        if !narrow {
            self.shelf.overlay_open = false;
        }
        let p = palette();
        let background = if p.dark {
            p.sidebar
        } else {
            Color32::from_rgb(247, 248, 250)
        };
        egui::Panel::top("shelf-window-header")
            .exact_size(window_chrome::HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(background))
            .show(root, |ui| {
                let mut rect = ui.max_rect();
                window_chrome::header(ui.ctx(), rect);
                window_chrome::set_background(ui.ctx(), background);
                rect.max.x -= window_chrome::reserve_width(ui.ctx()) + 12.0;
                window_chrome::bounded_ui(ui, rect, |ui| self.shelf_header(ui, blocked, narrow));
            });
        let expanded = self.shelf.sidebar_visible(narrow);
        let progress = drawer_progress(root.ctx(), expanded, narrow);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(background))
            .show(root, |ui| {
                let body = ui.max_rect();
                let width = SIDEBAR_WIDTH * progress;
                let mut page = body;
                if !narrow {
                    page.min.x += width;
                }
                let drawer = Rect::from_min_size(
                    body.min + vec2(width - SIDEBAR_WIDTH, 0.0),
                    vec2(SIDEBAR_WIDTH, body.height()),
                );
                if !narrow && width > 0.5 {
                    let mut side = child(ui, "library-sidebar", drawer);
                    self.sidebar(&mut side, blocked || !expanded);
                }
                let overlay = narrow && width > 0.5;
                let mut content = child(ui, "library-page", page);
                // Keep the page outline continuous while the sidebar slides and at both endpoints.
                content.painter().rect(
                    Rect::from_min_max(page.min, page.max + vec2(1.0, 0.0)),
                    egui::CornerRadius {
                        nw: 12,
                        sw: 12,
                        ..Default::default()
                    },
                    p.background,
                    egui::Stroke::new(1.0, p.border),
                    egui::StrokeKind::Inside,
                );
                if overlay {
                    // Only the scrim should dim the page, including during the slide.
                    let opacity = content.opacity();
                    content.disable();
                    content.set_opacity(opacity);
                }
                self.page(&mut content, blocked || overlay);
                if overlay {
                    ui.painter().rect_filled(
                        body,
                        0.0,
                        Color32::from_black_alpha((42.0 * progress) as u8),
                    );
                    let scrim = Rect::from_min_max(drawer.right_top(), body.max);
                    let outside =
                        ui.interact(scrim, ui.scope_id().with("dismiss-sidebar"), Sense::click());
                    if !blocked && outside.clicked() {
                        self.shelf.overlay_open = false;
                    }
                    ui.painter().rect_filled(drawer, 0.0, background);
                    let mut side = child(ui, "library-sidebar", drawer);
                    self.sidebar(&mut side, blocked || !expanded);
                }
            });
    }

    fn page(&mut self, ui: &mut Ui, blocked: bool) {
        let page = ui.max_rect();
        let stats = self.statistics.open;
        let layout = PageHeader::new(ui, page, self.language, stats);
        let title = self.shelf.title(self.language, stats);
        let heading = crate::ui::InterfaceWeight::Medium.font(ui.ctx(), interface_size(24.));
        if label(ui, layout.title, title, heading, palette().text) {
            ui.interact(
                layout.title,
                ui.scope_id().with("page-title"),
                Sense::hover(),
            )
            .on_hover_text(title);
        }
        if stats {
            let mut content = layout.content;
            content.min.y -= self.statistics.period_button_top_inset();
            self.statistics_content(&mut child(ui, "statistics", content), blocked);
            return;
        }

        let focus_search = !blocked && ui.input_mut(|input| self.search_shortcut.consume(input));
        if !blocked && ui.input_mut(|input| self.import_books_shortcut.consume(input)) {
            self.imports.pick_files();
        }
        let hint = shelf_search_hint(self.language, self.shelf.library.books().len());
        let mut toolbar = child(ui, "library-toolbar", page);
        if blocked && toolbar.is_enabled() {
            let opacity = toolbar.opacity();
            toolbar.disable();
            toolbar.set_opacity(opacity);
        }
        let search = search_field(
            &mut toolbar,
            layout.search,
            &mut self.shelf.query,
            &hint,
            crate::ui::ActionTip::shortcut(
                self.language.text("搜索", "Search"),
                &self.search_shortcut,
            ),
        );
        if blocked && search.has_focus() {
            search.surrender_focus();
        } else if focus_search {
            search.request_focus();
            self.shelf.focus_selected_book = false;
        }
        let import = import_button(
            &toolbar,
            layout.import,
            self.language.text("导入", "Import"),
        );
        if !blocked {
            self.imports.menu(&import, self.language, &self.import_books_shortcut, Some(&self.shelf));
        }
        let mut views = child(&mut toolbar, "views", layout.views);
        views.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = VIEW_GAP;
            for (list, icon, description) in [
                (
                    false,
                    Icon::GridView,
                    self.language.text("网格视图", "Grid view"),
                ),
                (
                    true,
                    Icon::ListView,
                    self.language.text("列表视图", "List view"),
                ),
            ] {
                let active = self.shelf.list_view == list;
                let button =
                    crate::ui::navigation_icon_button(ui, icon, active).action_tip(description);
                if !blocked && !active && button.clicked() {
                    self.shelf.list_view = list;
                    self.shelf.restore_scroll = true;
                    self.shelf.focus_selected_book = false;
                    self.persist_shelf_ui_state();
                    ui.ctx().request_repaint();
                }
            }
        });
        self.shelf_content(ui, layout.content, blocked, search);
    }
}

const CONTROL_GAP: f32 = 10.0;
const VIEW_GAP: f32 = 2.0;

fn toolbar_height() -> f32 {
    (interface_size(14.0) + 18.0).max(36.0)
}

pub(super) fn notice_offset() -> Vec2 {
    let bottom = window_chrome::HEIGHT + title_center_y() + toolbar_height() / 2.0;
    vec2(-24.0, bottom + 12.0)
}

struct PageHeader {
    title: Rect,
    search: Rect,
    import: Rect,
    views: Rect,
    content: Rect,
}

impl PageHeader {
    fn new(ui: &Ui, page: Rect, language: AppLanguage, stats: bool) -> Self {
        let inset = (ui.ctx().content_rect().width() * 0.026)
            .clamp(24.0, 48.0)
            .round();
        let area = page.shrink2(vec2(inset, 0.0));
        let height = toolbar_height();
        let title_y = area.top() + title_center_y();
        let mut title =
            Rect::from_center_size(pos2(area.center().x, title_y), vec2(area.width(), height));
        let mut search = Rect::NOTHING;
        let mut import = Rect::NOTHING;
        let mut views = Rect::NOTHING;
        let mut content = area;
        content.min.y = title.bottom() + SECTION_GAP;
        if stats {
            title = crate::statistics::content_rect(title);
        } else {
            let import_w = ui
                .painter()
                .layout_no_wrap(
                    language.text("导入", "Import").into(),
                    FontId::proportional(interface_size(14.0)),
                    palette().text,
                )
                .size()
                .x
                + 51.0;
            let size = crate::ui::ICON_BUTTON_SIZE;
            let views_width = 2.0 * size + VIEW_GAP;
            views = Rect::from_center_size(
                pos2(area.right() - views_width / 2.0, title_y),
                vec2(views_width, size),
            );
            import = Rect::from_min_size(
                pos2(views.left() - CONTROL_GAP - import_w, title.top()),
                vec2(import_w, height),
            );
            // Shrink the search box before truncating the heading in narrow windows.
            let search_right = import.left() - CONTROL_GAP;
            let title_gap = 16.0;
            let search_limit = (search_right - area.left() - title_gap - 112.0).max(96.0);
            let search_width = (page.width() * 0.26).clamp(168.0, 280.0).min(search_limit);
            search = Rect::from_min_max(
                pos2(search_right - search_width, title.top()),
                pos2(search_right, title.bottom()),
            );
            title.max.x = search.left() - title_gap;
            // Cards include their own inset. Keep their covers aligned with the title.
            content.min.x -= f32::from(COVER_INSET);
            content.max.x += f32::from(COVER_INSET) + SHELF_SCROLLBAR_GUTTER;
            content.max.x = content.right().min(page.right());
            content.min.y -= f32::from(COVER_INSET);
        }
        Self {
            title,
            search,
            import,
            views,
            content,
        }
    }
}

fn search_field(
    ui: &mut Ui,
    rect: Rect,
    query: &mut String,
    hint: &str,
    tip: crate::ui::ActionTip<'_>,
) -> Response {
    let p = palette();
    let id = ui.scope_id().with("search");
    let focused = ui.memory(|mem| mem.has_focus(id));
    ui.painter().rect(
        rect,
        18.0,
        p.background,
        egui::Stroke::new(1.0, if focused { p.icon } else { p.border }),
        egui::StrokeKind::Inside,
    );
    let icon_rect =
        Rect::from_center_size(pos2(rect.left() + 21.0, rect.center().y), Vec2::splat(17.0));
    paint_icon(ui, icon_rect, Icon::Search, p.icon);
    ui.interact(icon_rect, id.with("hint"), Sense::hover())
        .action_tip(tip);
    let mut inner = rect.shrink2(vec2(13.0, 2.0));
    inner.min.x = icon_rect.right() + 8.0;
    let mut cleared = false;
    if !query.is_empty() {
        let clear = Rect::from_center_size(
            pos2(rect.right() - 18.0, rect.center().y),
            Vec2::splat(22.0),
        );
        let response = ui
            .interact(clear, id.with("clear"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().circle_filled(
            clear.center(),
            11.0,
            crate::ui::action_fill(&response, false),
        );
        paint_icon(
            ui,
            Rect::from_center_size(clear.center(), Vec2::splat(14.0)),
            Icon::X,
            p.icon,
        );
        if response.clicked()
            || (focused
                && ui.is_enabled()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
        {
            query.clear();
            cleared = true;
            ui.memory_mut(|mem| mem.request_focus(id));
        }
        inner.max.x = clear.left() - 2.0;
    }
    let mut input = child(ui, "search-input", inner);
    input.visuals_mut().weak_text_color = Some(p.muted);
    let mut response = input.add_sized(
        inner.size(),
        egui::TextEdit::singleline(query)
            .id(id)
            .hint_text(hint)
            .text_color(p.text)
            .margin(egui::Margin::ZERO)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER),
    );
    if cleared {
        response.mark_changed();
    }
    response
}

fn import_button(ui: &Ui, rect: Rect, label: &str) -> Response {
    let response = ui
        .interact(rect, ui.scope_id().with("import"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = palette();
    let animation = response.id.with("import-ink");
    let pressed =
        response.is_pointer_button_down_on() && ui.input(|input| input.pointer.primary_down());
    if pressed || response.clicked() {
        ui.ctx().animate_value_with_time(animation, 0.45, 0.0);
    }
    let opacity = if pressed {
        0.45
    } else {
        ui.ctx().animate_value_with_time(animation, 1.0, 0.16)
    };
    let ink = p.background.gamma_multiply(opacity);
    let overlay = if response.hovered() || response.has_focus() {
        p.background.gamma_multiply(0.12)
    } else {
        crate::ui::action_fill(&response, false)
    };
    ui.painter()
        .rect_filled(rect, rect.height() / 2.0, p.text.blend(overlay));
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(interface_size(14.0)),
        ink,
    );
    let x = rect.center().x - (galley.size().x + 21.0) / 2.0;
    let y = rect.center().y;
    paint_icon(
        ui,
        Rect::from_center_size(pos2(x + 8.0, y), Vec2::splat(16.0)),
        Icon::Plus,
        ink,
    );
    ui.painter().galley(
        pos2(x + 21.0, visually_centered_text_y(y, &galley)),
        galley,
        ink,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    response
}

#[cfg(test)]
#[path = "chrome_tests.rs"]
mod tests;
