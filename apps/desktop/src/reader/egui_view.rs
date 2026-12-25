use crate::ui::ActionTipExt as _;
use crate::plugins::chat_media::ChatImagePreview;
use crate::ui::image_preview::update_preview_zoom;
use rebook_publication::BookSource as _;
#[cfg(test)]
use crate::ui::image_preview::{
    IMAGE_PREVIEW_MAX_ZOOM, IMAGE_PREVIEW_MIN_ZOOM, clamp_preview_pan,
    preview_fit_scale, show_image_preview_area, zoom_from_wheel,
};
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange};
use egui::{AtomExt as _, Color32, Pos2, Rect, RichText, TextureId, Vec2};
use rebook_layout::{SpreadMode, reading_content_left, reading_content_width};
use rebook_reader::{PageDirection, ReaderImage, SelectionGranularity};

use super::chat_autocomplete::{
    ChatReference, ChatReferenceKind, chat_reference_token, move_suggestion_index,
};
use super::chat_markdown::ChatMarkdownState;
use super::chrome::{self, MIN_READER_CONTENT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH};
use super::{
    AnnotationDraft, AssistantPanel, DesktopReader, GeneratedTocDraft, ImagePointerState,
    ImagePressCandidate, ReaderOverlay, SelectedImage, SidebarTab, focus_scroll_content_height,
    focus_unit_screen_center_y, focus_unit_target_offset_for_rect,
};
use crate::plugins::{ChatCommand, ChatRole, PdfOcrViewMode, chat_command_suggestions};
use crate::preferences::AppLanguage;
use crate::settings::ReaderSettingsChange;
use crate::ui::{
    Icon, ToastKind, dialog_action_button, icon, icon_button, navigation_button,
    navigation_text_button, paint_icon, palette, selectable_icon_button, show_toast,
    small_icon_button,
};

pub(super) const SIDEBAR_WIDTH: f32 = 256.0;
const SIDEBAR_PADDING: i8 = 8;
pub(super) const ASSISTANT_WIDTH: f32 = 340.0;
const ASSISTANT_MIN_WIDTH: f32 = 300.0;
const ASSISTANT_MAX_WIDTH: f32 = 560.0;
const ASSISTANT_SIDE_PADDING: i8 = 14;
const ASSISTANT_SLIDE_DISTANCE: f32 = 8.0;
const ASSISTANT_SCROLLBAR_GUTTER: f32 = 14.0;
const FOCUS_MIN_TEXT_WIDTH: f32 = 400.0;
const FOCUS_OVERLAY_GAP: f32 = 12.0;
const FOCUS_OVERLAY_INSET: f32 = 16.0;
const FOCUS_NOTE_MIN_WIDTH: f32 = 120.0;
const FOCUS_NOTE_MAX_WIDTH: f32 = 338.0;
const CLASSIC_THOUGHT_WIDTH: f32 = 360.0;
const CLASSIC_THOUGHT_TEXT: Color32 = Color32::from_rgb(242, 242, 244);
const CLASSIC_THOUGHT_HINT: Color32 = Color32::from_rgb(190, 190, 194);
const CLASSIC_THOUGHT_SELECTION: Color32 = Color32::from_rgb(49, 99, 153);
const FOCUS_MIN_SIDE_SPACE: f32 = 24.0;
const FOCUS_MIN_READER_WIDTH: f32 = FOCUS_MIN_TEXT_WIDTH + FOCUS_MIN_SIDE_SPACE * 2.0;
const PANEL_RESIZE_HANDLE_WIDTH: f32 = 8.0;
const ASSISTANT_EMPTY_TOP_PADDING: f32 = 12.0;

#[cfg(test)]
#[path = "focus_chat_sidebar_tests.rs"]
mod focus_chat_sidebar_tests;
#[cfg(test)]
#[path = "thought_popup_tests.rs"]
mod thought_popup_tests;
const ASSISTANT_BOTTOM_PADDING: f32 = 12.0;
const ASSISTANT_COMPOSER_RESERVED_HEIGHT: f32 = 52.0;
const ASSISTANT_INPUT_HEIGHT: f32 = crate::ui::ICON_BUTTON_SIZE;
const ASSISTANT_INPUT_ACTION_GAP: f32 = 6.0;
const ASSISTANT_PENDING_IMAGE_SIZE: f32 = 40.0;
const ASSISTANT_SELECTION_SCROLL_EDGE: f32 = 36.0;
const ASSISTANT_SELECTION_SCROLL_MIN_SPEED: f32 = 90.0;
const ASSISTANT_SELECTION_SCROLL_MAX_SPEED: f32 = 640.0;
const ASSISTANT_KEYBOARD_SCROLL_STEP: f32 = 64.0;
pub(super) use super::chrome::TOOLBAR_HEIGHT;
use super::chrome::HEADER_EDGE_FADE_HEIGHT;
pub(super) const TOOLBAR_CONTROL_SIZE: f32 = crate::ui::ICON_BUTTON_SIZE;
const TOOLBAR_TITLE_SIZE: f32 = 15.0;
const TOC_SCROLL_ID_SALT: &str = "reader-toc-scroll";
const WHEEL_PAGE_THRESHOLD: f32 = 18.0;
const WHEEL_TURN_COOLDOWN: Duration = Duration::from_millis(120);
// ScrollArea rounds the content origin and sizes to the UI/physical pixel
// grid, so the resting offset at the end of a scroll trails the layout's own
// maximum by a fraction of a pixel. The cross-section boundary check has to
// tolerate that residue (MOTION_EPSILON is far below the rounding step) or
// scrolling past the section end never reaches go_to_adjacent_section.
const SCROLL_BOUNDARY_EPSILON: f32 = 2.0;

fn scroll_at_boundary(direction: PageDirection, offset_y: f32, max_offset: f32) -> bool {
    match direction {
        PageDirection::Previous => offset_y <= SCROLL_BOUNDARY_EPSILON,
        PageDirection::Next => offset_y >= max_offset - SCROLL_BOUNDARY_EPSILON,
    }
}
const IMAGE_LONG_PRESS_DURATION: Duration = Duration::from_millis(500);
const IMAGE_LONG_PRESS_MAX_TRAVEL: f32 = 8.0;

const AUTO_HIDE_CURSOR_DELAY: Duration = Duration::from_millis(2500);

const fn should_hide_reader_cursor(
    auto_hide_cursor: bool,
    pointer_idle: bool,
    interaction_blocked: bool,
    floating_sidebar_visible: bool,
    assistant_visible: bool,
) -> bool {
    auto_hide_cursor
        && pointer_idle
        && !interaction_blocked
        && !floating_sidebar_visible
        && !assistant_visible
}

const fn reader_menu_close_requested(overlay: ReaderOverlay, escape_pressed: bool) -> bool {
    matches!(overlay, ReaderOverlay::Menu | ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode) && escape_pressed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClassicNavigationAction {
    PreviousReadingUnit,
    NextReadingUnit,
    PreviousPage,
    NextPage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TocKeyboardAction {
    Previous,
    Next,
    Expand,
    Collapse,
    Activate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ModifierTapState {
    #[default]
    Idle,
    Armed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModifierTapInput {
    CleanPress,
    ChordedPress,
    Release,
    OtherInput,
    FocusLost,
}

fn advance_modifier_tap(state: &mut ModifierTapState, input: ModifierTapInput) -> bool {
    match input {
        ModifierTapInput::CleanPress => *state = ModifierTapState::Armed,
        ModifierTapInput::ChordedPress => *state = ModifierTapState::Cancelled,
        ModifierTapInput::OtherInput if *state == ModifierTapState::Armed => {
            *state = ModifierTapState::Cancelled;
        }
        ModifierTapInput::Release => {
            let triggered = *state == ModifierTapState::Armed;
            *state = ModifierTapState::Idle;
            return triggered;
        }
        ModifierTapInput::FocusLost => *state = ModifierTapState::Idle,
        ModifierTapInput::OtherInput => {}
    }
    false
}

fn modifier_tap_triggered(
    state: &mut ModifierTapState,
    events: &[egui::Event],
    modifier_key: egui::Key,
) -> bool {
    let mut triggered = false;
    for event in events {
        let input = match event {
            egui::Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } if *key == modifier_key => {
                if *repeat {
                    continue;
                }
                if modifiers.ctrl || modifiers.shift || modifiers.mac_cmd || modifiers.command {
                    ModifierTapInput::ChordedPress
                } else {
                    ModifierTapInput::CleanPress
                }
            }
            egui::Event::Key {
                key,
                pressed: false,
                ..
            } if *key == modifier_key => ModifierTapInput::Release,
            egui::Event::Key { pressed: true, .. }
            | egui::Event::Text(_)
            | egui::Event::Copy
            | egui::Event::Cut
            | egui::Event::Paste(_)
            | egui::Event::PointerButton { pressed: true, .. }
            | egui::Event::MouseWheel { .. }
            | egui::Event::Zoom(_)
            | egui::Event::Rotate(_) => ModifierTapInput::OtherInput,
            egui::Event::ModifiersChanged(modifiers)
                if modifiers.ctrl || modifiers.shift || modifiers.mac_cmd || modifiers.command =>
            {
                ModifierTapInput::OtherInput
            }
            egui::Event::WindowFocused(false) => ModifierTapInput::FocusLost,
            _ => continue,
        };
        triggered |= advance_modifier_tap(state, input);
    }
    triggered
}

fn is_bare_left_alt_shortcut(shortcut: egui::KeyboardShortcut) -> bool {
    shortcut.logical_key == egui::Key::AltLeft && shortcut.modifiers == egui::Modifiers::NONE
}

const fn toc_keyboard_navigation_enabled(is_focus_mode: bool, sidebar_pinned: bool) -> bool {
    is_focus_mode || !sidebar_pinned
}

pub(super) fn shortcut_has_fresh_press(input: &egui::InputState, shortcut: &egui::KeyboardShortcut) -> bool {
    input.raw.events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } if *key == shortcut.logical_key
                && modifiers.matches_logically(shortcut.modifiers)
        )
    })
}

fn paint_reader_header(
    painter: &egui::Painter,
    header: Rect,
    paper: Color32,
    opacity: f32,
    scroll: bool,
) {
    if !header.is_positive() { return; }
    chrome::paint_header_shadow(painter, header, paper, opacity);
    let painter = painter.with_clip_rect(header);
    if !scroll || opacity >= 0.999 {
        painter.rect_filled(header, 0.0, paper);
        return;
    }
    // Only scrolling content extends underneath this inner strip.
    let top = (header.bottom() - HEADER_EDGE_FADE_HEIGHT).max(header.top());
    painter.rect_filled(Rect::from_min_max(header.min, Pos2::new(header.right(), top)), 0.0, paper);
    let mut mesh = egui::Mesh::default();
    for (pos, color) in [
        (Pos2::new(header.left(), top), paper),
        (Pos2::new(header.right(), top), paper),
        (header.right_bottom(), paper.gamma_multiply(opacity)),
        (header.left_bottom(), paper.gamma_multiply(opacity)),
    ] { mesh.vertices.push(egui::epaint::Vertex { pos, uv: egui::epaint::WHITE_UV, color }); }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn focus_edge_index(unit_count: usize, last: bool) -> Option<usize> {
    unit_count
        .checked_sub(1)
        .map(|last_index| if last { last_index } else { 0 })
}

#[derive(Default)]
pub(super) struct FocusNavigationRepeat {
    held: Option<(PageDirection, Instant)>,
}

#[derive(Debug, PartialEq, Eq)]
enum FocusChatShortcutAction {
    Open,
    Close,
    IgnoreRepeat,
}

fn focus_chat_shortcut_action(
    input: &mut egui::InputState,
    shortcuts: &crate::preferences::ShortcutBindings,
    open: bool,
    suggestions_active: bool,
) -> Option<FocusChatShortcutAction> {
    // Leave completion keys for the composer, which runs after reader shortcuts.
    if open && suggestions_active && input.key_pressed(egui::Key::Tab) {
        return None;
    }
    for shortcut in shortcuts.iter() {
        let fresh = shortcut_has_fresh_press(input, shortcut);
        if crate::preferences::consume_exact_shortcut(input, shortcut) {
            return Some(if !fresh {
                FocusChatShortcutAction::IgnoreRepeat
            } else if open {
                FocusChatShortcutAction::Close
            } else {
                FocusChatShortcutAction::Open
            });
        }
    }
    None
}

impl FocusNavigationRepeat {
    fn poll(&mut self, direction: Option<PageDirection>, fresh: bool, now: Instant) -> bool {
        let Some(direction) = direction else {
            self.held = None;
            return false;
        };
        if fresh {
            self.held = Some((direction, now + Duration::from_millis(350)));
            return true;
        }
        if let Some((held, next)) = self.held.as_mut()
            && *held == direction
            && now >= *next
        {
            // Never catch up with a burst after a slow frame.
            *next = now + Duration::from_millis(200);
            return true;
        }
        false
    }
}

fn next_toc_keyboard_row(
    current: Option<usize>,
    active: Option<usize>,
    row_count: usize,
    direction: PageDirection,
) -> Option<usize> {
    if row_count == 0 {
        return None;
    }
    let base = match current {
        Some(row) if row < row_count => Some(row),
        _ => match active {
            Some(row) if row < row_count => Some(row),
            _ => None,
        },
    };
    Some(match direction {
        PageDirection::Previous => base.unwrap_or(row_count).saturating_sub(1),
        PageDirection::Next => base.map_or(0, |row| row.saturating_add(1).min(row_count - 1)),
    })
}

const fn toc_expansion_target(
    action: TocKeyboardAction,
    has_children: bool,
    expanded: bool,
) -> Option<bool> {
    match (action, has_children, expanded) {
        (TocKeyboardAction::Expand, true, false) => Some(true),
        (TocKeyboardAction::Collapse, true, true) => Some(false),
        _ => None,
    }
}

const fn classic_navigation_action(
    left: bool,
    right: bool,
    up: bool,
    down: bool,
    page_up: bool,
    page_down: bool,
    space: bool,
) -> Option<ClassicNavigationAction> {
    if left {
        Some(ClassicNavigationAction::PreviousReadingUnit)
    } else if right {
        Some(ClassicNavigationAction::NextReadingUnit)
    } else if up || page_up {
        Some(ClassicNavigationAction::PreviousPage)
    } else if down || page_down || space {
        Some(ClassicNavigationAction::NextPage)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct AssistantComposerKeys {
    input_had_focus: bool,
    initial_suggestion_count: usize,
    movement: AssistantSuggestionMovement,
    acceptance: AssistantSuggestionAcceptance,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssistantSuggestionMovement {
    None,
    Forward,
    Backward,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssistantSuggestionAcceptance {
    None,
    Tab,
    Enter,
}

struct AssistantComposerRender {
    composer_rect: Rect,
    input_response: egui::Response,
    submit: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReaderFramePlan {
    pub(crate) rect: Rect,
    pub(crate) scene_id: u64,
    pub(crate) scene_revision: u64,
    pub(crate) background: peniko::Color,
    /// Horizontal body origin already painted into the texture.
    pub(crate) content_left: f32,
    pub(crate) preview_left: f32,
    pub(crate) reflow_pending: bool,
    /// Scroll views can paint newly exposed content from the installed layout
    /// without waiting for the background layout to finish.
    pub(crate) live_resize_preview: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReaderPageTexture {
    pub(crate) id: TextureId,
    pub(crate) size: Vec2,
    pub(crate) content_left: f32,
}

impl ReaderPageTexture {
    pub(crate) fn destination(self, page_rect: Rect, preview_left: f32) -> Rect {
        Rect::from_min_size(
            page_rect.min + Vec2::new(preview_left - self.content_left, 0.0),
            self.size,
        )
    }
}

fn resize_preview_left(width: f32, layout_width: f32, style: &rebook_layout::ReaderStyle) -> f32 {
    if style.spread == SpreadMode::Double && (width - layout_width).abs() > 0.1 {
        // Keep the installed column count throughout a drag. Crossing the
        // one/two-column breakpoint must not move the old body back and forth.
        (reading_content_left(layout_width, style) + (width - layout_width) * 0.5)
            .max(style.minimum_horizontal_margin)
    } else {
        reading_content_left(width, style)
    }
}

fn selected_image_layer_id() -> egui::LayerId {
    // This is a reader-content decoration, not a global overlay. Keeping it in
    // the middle order lets foreground modals and their backdrops cover it.
    egui::LayerId::new(egui::Order::Middle, egui::Id::unique("reader-selected-image"))
}

fn constrained_panel_widths(
    viewport_width: f32,
    sidebar_width: f32,
    assistant_width: f32,
    sidebar_consumes_width: bool,
    assistant_consumes_width: bool,
) -> (f32, f32) {
    let mut sidebar_width = sidebar_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    let mut assistant_width = assistant_width.clamp(ASSISTANT_MIN_WIDTH, ASSISTANT_MAX_WIDTH);
    let available = (viewport_width - MIN_READER_CONTENT_WIDTH).max(0.0);

    match (sidebar_consumes_width, assistant_consumes_width) {
        (true, true) => {
            let minimum_total = SIDEBAR_MIN_WIDTH + ASSISTANT_MIN_WIDTH;
            if available < minimum_total {
                sidebar_width = available * SIDEBAR_MIN_WIDTH / minimum_total;
                assistant_width = available - sidebar_width;
            } else {
                let mut excess = (sidebar_width + assistant_width - available).max(0.0);
                let assistant_reduction =
                    excess.min((assistant_width - ASSISTANT_MIN_WIDTH).max(0.0));
                assistant_width -= assistant_reduction;
                excess -= assistant_reduction;
                sidebar_width -= excess.min((sidebar_width - SIDEBAR_MIN_WIDTH).max(0.0));
            }
        }
        (true, false) => sidebar_width = sidebar_width.min(available),
        (false, true) => assistant_width = assistant_width.min(available),
        (false, false) => {}
    }

    (sidebar_width, assistant_width)
}

fn focus_assistant_sidebar_width(viewport_width: f32, preferred: f32) -> Option<f32> {
    let maximum = (viewport_width - FOCUS_MIN_READER_WIDTH).min(ASSISTANT_MAX_WIDTH);
    (maximum >= ASSISTANT_MIN_WIDTH).then(|| {
        preferred
            .clamp(ASSISTANT_MIN_WIDTH, ASSISTANT_MAX_WIDTH)
            .min(maximum)
    })
}

fn panel_resize_pointer(
    ctx: &egui::Context,
    id: &'static str,
    edge_x: f32,
    covered_by_drawer: bool,
) -> Option<f32> {
    let viewport = ctx.content_rect();
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let top = viewport.top();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let top = viewport.top() + TOOLBAR_HEIGHT;
    let response = egui::Area::new(egui::Id::unique(id))
        .fade_in(false)
        .order(if covered_by_drawer {
            egui::Order::Background
        } else {
            egui::Order::Foreground
        })
        .fixed_pos(Pos2::new(
            edge_x - PANEL_RESIZE_HANDLE_WIDTH / 2.0,
            top,
        ))
        .show(ctx, |ui| {
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(PANEL_RESIZE_HANDLE_WIDTH, (viewport.bottom() - top).max(1.0)),
                if covered_by_drawer { egui::Sense::hover() } else { egui::Sense::drag() },
            );
            let response = if covered_by_drawer {
                response
            } else {
                response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
            };
            let stroke = if !covered_by_drawer && response.dragged() {
                egui::Stroke::new(1.5, palette().accent)
            } else if !covered_by_drawer && response.hovered() {
                egui::Stroke::new(1.0, palette().accent.gamma_multiply(0.65))
            } else {
                egui::Stroke::new(1.0, palette().border.gamma_multiply(0.45))
            };
            ui.painter()
                .vline(rect.center().x, rect.top()..=rect.bottom(), stroke);
            response
        })
        .inner;
    if covered_by_drawer {
        return None;
    }
    // The divider owns its strip through the integrated title bar as well.
    // Resizing there must not also start a native window drag.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    crate::app::window_chrome::exclude(ctx, response.rect);
    response
        .dragged()
        .then(|| response.interact_pointer_pos().map(|position| position.x))
        .flatten()
}

fn pdf_toc_editor_table(
    ui: &mut egui::Ui,
    draft: &mut GeneratedTocDraft,
    language: AppLanguage,
    page_count: usize,
    max_height: f32,
) -> Option<usize> {
    let column_spacing = ui.spacing().item_spacing.x;
    let level_width = 52.0;
    let page_width = 68.0;
    let action_width = 44.0;
    let title_width = (ui.available_width()
        - level_width
        - page_width
        - action_width
        - column_spacing * 3.0
        - 12.0)
        .clamp(140.0, 360.0);
    let header = |text| {
        egui::Label::new(
            RichText::new(text)
                .size(crate::ui::scaled_font_size(12.0))
                .strong()
                .color(palette().muted),
        )
    };
    ui.horizontal(|ui| {
        ui.add_sized([level_width, 24.0], header(language.text("层级", "Level")));
        ui.add_sized(
            [title_width, 24.0],
            header(language.text("目录标题", "Contents title")),
        );
        ui.add_sized([page_width, 24.0], header(language.text("页码", "Page")));
        ui.add_sized(
            [action_width, 24.0],
            header(language.text("操作", "Action")),
        );
    });
    ui.separator();
    ui.add_space(4.0);
    let mut remove = None;
    egui::ScrollArea::vertical()
        .max_height(max_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (index, entry) in draft.entries.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [level_width, 30.0],
                        egui::DragValue::new(&mut entry.depth)
                            .range(0..=6)
                            .prefix("L"),
                    )
                    .action_tip(language.text("目录层级", "Hierarchy level"));
                    ui.add_sized(
                        [title_width, 30.0],
                        egui::TextEdit::singleline(&mut entry.title)
                            .align(egui::Align2::LEFT_CENTER),
                    );
                    ui.add_sized(
                        [page_width, 30.0],
                        egui::DragValue::new(&mut entry.physical_page).range(1..=page_count),
                    );
                    ui.allocate_ui_with_layout(
                        Vec2::new(action_width, 30.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if small_icon_button(ui, Icon::Trash2)
                                .action_tip(language.text("删除", "Delete"))
                                .clicked()
                            {
                                remove = Some(index);
                            }
                        },
                    );
                });
            }
        });
    remove
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "reader page geometry is viewport-bounded and represented as f32 by egui"
)]
fn page_image_left(page: &rebook_renderer::PageDisplayList) -> Option<f32> {
    page.authored_paper()
        .map(|p| p.0)
        .or_else(|| page.image_bounds())
        .map(|bounds| bounds.x0)
        .filter(|left| left.is_finite())
        .map(|left| left as f32)
}

fn uses_pdf_page_alignment(format: rebook_formats::BookFormat, ocr_mode: PdfOcrViewMode) -> bool {
    format == rebook_formats::BookFormat::Pdf && ocr_mode == PdfOcrViewMode::Original
}

fn supports_image_preview(format: rebook_formats::BookFormat, ocr_mode: PdfOcrViewMode) -> bool {
    !uses_pdf_page_alignment(format, ocr_mode)
}

impl DesktopReader {
    pub(super) fn preview_content_left(&self, width: f32) -> f32 {
        if self.source.book().metadata.layout == rebook_publication::RenditionLayout::PrePaginated {
            width * 0.5
        } else {
            resize_preview_left(
                width,
                self.reader.viewport().width as f32,
                &self.reader.style(),
            )
        }
    }

    pub(super) fn preview_offset_x(&self, width: f32) -> f32 {
        self.preview_content_left(width)
            - self.preview_content_left(self.reader.viewport().width as f32)
    }
    pub(crate) fn prepare_sidebar_cover(
        &mut self,
        ctx: &egui::Context,
        covers: &mut crate::shelf::covers::CoverCache,
    ) {
        covers.begin_frame(ctx);
        self.cover_texture = if self.ui.sidebar_motion.value > 0.001 {
            self.cover.as_ref().and_then(|source| {
                covers.texture_sized(ctx, &self.book_id, source, chrome::SIDEBAR_COVER_SIZE)
            })
        } else {
            None
        };
    }

    fn focus_content_right(&self, page_rect: Rect) -> f32 {
        let style = self.reader.style();
        page_rect.left()
            + reading_content_left(page_rect.width(), &style)
            + reading_content_width(page_rect.width(), &style)
    }

    fn focus_thought_bounds(&self, page_rect: Rect, right_edge: f32) -> (f32, f32) {
        let installed_width = self.reader.viewport().width as f32;
        let installed_right = page_rect.left()
            + self.preview_content_left(page_rect.width())
            + reading_content_width(installed_width, &self.reader.style());
        // The previous layout can still be on screen while the new page width is reflowed.
        let content_right = self.focus_content_right(page_rect)
            .max(installed_right)
            .min(page_rect.right());
        focus_side_overlay_bounds(content_right, right_edge, FOCUS_NOTE_MAX_WIDTH)
    }

    pub(crate) fn ui(
        &mut self,
        root_ui: &mut egui::Ui,
        page_texture: Option<ReaderPageTexture>,
        interaction_blocked: bool,
    ) -> ReaderFramePlan {
        let ctx = root_ui.ctx().clone();
        self.poll_annotation_edits(&ctx);
        let now = Instant::now();
        if self.completion.is_none() {
            self.prepare_nearby_footnotes(&ctx);
        }
        self.statistics.tick(
            ctx.input(|i| i.focused)
                && self.completion.is_none()
                && !interaction_blocked
                && self.ui.overlay != ReaderOverlay::Menu
                && !(self.ui.assistant_panel.is_some() && ctx.text_edit_focused()),
            ctx.input(|i| {
                i.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key { pressed: true, .. }
                            | egui::Event::PointerButton { pressed: true, .. }
                            | egui::Event::MouseWheel { .. }
                            | egui::Event::Text(_)
                    )
                })
            }),
            self.snapshot.total_progression,
        );
        if self.completion.is_none() {
            ctx.request_repaint_after(Duration::from_secs(1));
            self.advance_frame(now);
        }
        if self.completion.is_none() {
            self.apply_pending_focus_wheel_turn();
            self.close_thought_popup_on_outside_click(&ctx);
            self.copy_shortcut(&ctx, interaction_blocked);
            self.keyboard_shortcuts(&ctx, interaction_blocked);
        }
        if self.completion.is_none() {
            self.request_frame_repaint(&ctx);
            if let Some(deadline) = self.next_transient_message_deadline() {
                ctx.request_repaint_after(deadline.saturating_duration_since(now));
            }
        }

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let screen = ctx.content_rect();
            crate::app::window_chrome::header(
                &ctx,
                Rect::from_min_size(screen.min, Vec2::new(screen.width(), TOOLBAR_HEIGHT)),
            );
            crate::app::window_chrome::set_background(
                &ctx,
                color32(self.reader.style().background),
            );
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        self.window_menu(&ctx);
        if self.completion.is_some() {
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            egui::Panel::top("completion-header-space")
                .exact_size(TOOLBAR_HEIGHT)
                .show(root_ui, |_| {});
            return self.completion_page_ui(root_ui, interaction_blocked);
        }
        let (sidebar_progress, assistant_progress) = self.show_side_panels(root_ui);
        let floating_sidebar_visible = !self.ui.sidebar_pinned && sidebar_progress > 0.001;

        let background = self.reader.style().background;
        let background_ui = color32(background);
        let mut page_rect = Rect::NOTHING;
        let mut toolbar_rect = Rect::NOTHING;
        let mut thought_right_edge = 0.0;
        let layout_thoughts = self.is_focus_mode()
            && self.thought_popup.is_some()
            && !interaction_blocked
            && !self.preview_is_open()
            && !self.ui.overlay_visible();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(background_ui))
            .show(root_ui, |ui| {
                let (header_rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), TOOLBAR_HEIGHT), egui::Sense::hover(),
                );
                toolbar_rect = header_rect;
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                {
                    let right = (ctx.content_rect().right()
                        - crate::app::window_chrome::reserve_width(&ctx)
                        - TOOLBAR_CONTROL_SIZE - 12.0).min(header_rect.right());
                    toolbar_rect.max.x = right.max(header_rect.left() + 1.0);
                }
                let scroll = self.is_scroll_mode();
                let mut content_rect = Rect::from_min_max(
                    Pos2::new(header_rect.left(), header_rect.top() + chrome::content_top_inset(scroll)),
                    ui.max_rect().right_bottom(),
                );
                thought_right_edge = content_rect.right().min(crate::ui::overlay_rect(&ctx).right());
                if layout_thoughts
                    && self.focus_thought_bounds(content_rect, thought_right_edge).1
                        < FOCUS_NOTE_MIN_WIDTH
                {
                    // Reserve a column inside the reader when its usual gutter is too narrow.
                    content_rect.max.x = (thought_right_edge
                        - FOCUS_NOTE_MIN_WIDTH
                        - FOCUS_OVERLAY_GAP
                        - FOCUS_OVERLAY_INSET)
                        .max(content_rect.left() + 1.0);
                }
                ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(content_rect));
                    let size = Vec2::new(ui.available_width(), ui.available_height().max(1.0));
                    if scroll {
                        page_rect = ui
                            .scope(|ui| {
                                if self.assistant_is_docked()
                                    && self.ui.assistant_panel.is_some()
                                    && assistant_progress > 0.001
                                {
                                    // Inset the floating bar beyond the divider's drag
                                    // strip without taking width away from the text.
                                    ui.spacing_mut().scroll.bar_outer_margin =
                                        PANEL_RESIZE_HANDLE_WIDTH / 2.0 + 4.0;
                                }
                                self.scroll_content(
                                    ui,
                                    size,
                                    page_texture,
                                    background_ui,
                                    interaction_blocked,
                                )
                            })
                            .inner;
                    } else {
                        let response = if let Some(texture) = page_texture {
                            let (rect, response) =
                                ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                            let painter = ui.painter().with_clip_rect(rect);
                            painter.rect_filled(rect, 0.0, background_ui);
                            let texture_rect =
                                texture.destination(rect, self.preview_content_left(rect.width()));
                            painter.image(
                                texture.id,
                                texture_rect,
                                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            response
                        } else {
                            let (rect, response) =
                                ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                            ui.painter().rect_filled(rect, 0.0, background_ui);
                            response
                        };
                        page_rect = response.rect;
                        let pdf_captured = self.pdf_canvas_input(&response, interaction_blocked);
                        if !self.preview_is_open() && !pdf_captured {
                            self.pointer_interaction(&response);
                            self.wheel_interaction(&response, interaction_blocked);
                        }
                    }
                    let brightness=self.panel.profiles.draft.brightness;
                    if brightness<100{
                        ui.painter().rect_filled(page_rect,0.,Color32::from_black_alpha(((100-brightness) as f32*2.55) as u8));
                    }
                    self.resize_canvas(
                        f64::from(page_rect.width()),
                        f64::from(page_rect.height()),
                        ui.ctx().pixels_per_point(),
                    );
                    self.request_frame_repaint(ui.ctx());

                });
                let opacity = self.toolbar_opacity();
                paint_reader_header(ui.painter(), header_rect, background_ui, opacity, scroll);
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                crate::app::window_chrome::set_controls_visibility(&ctx, opacity);
                let toolbar_hover_blocked = interaction_blocked
                    || floating_sidebar_visible
                    || self.pdf_toc.editing
                    || self.preview_is_open()
                    || self.ui.overlay != ReaderOverlay::None
                    || self.ui.overlay_visible()
                    || ctx.memory(|memory| memory.top_modal_layer().is_some());
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                crate::app::window_chrome::bounded_ui(ui, toolbar_rect, |ui| {
                    self.toolbar(ui, toolbar_hover_blocked);
                });
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                ui.scope_builder(egui::UiBuilder::new().max_rect(toolbar_rect), |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(toolbar_rect));
                    self.toolbar(ui, toolbar_hover_blocked);
                });
            });

        if floating_sidebar_visible {
            self.floating_sidebar(&ctx, sidebar_progress);
        }
        self.header_sidebar_toggles(&ctx, page_rect, sidebar_progress);
        if self.toolbar_opacity() > 0.0 {
            paint_toolbar_title(
                root_ui,
                toolbar_rect,
                page_rect.center().x,
                self.current_chapter_title(),
                3.0 + self.pdf_ocr_toolbar_control_count(),
            );
        }
        if self.is_focus_mode() {
            self.focus_actions_overlay(&ctx, page_rect);
            self.focus_assistant_overlay(&ctx, page_rect);
        }
        if !interaction_blocked && !self.preview_is_open() && !self.ui.overlay_visible() {
            if self.is_focus_mode() && !layout_thoughts && self.thought_popup.is_some() {
                ctx.request_repaint();
            }
            self.thought_popup_overlay(&ctx, page_rect, thought_right_edge);
        }
        self.pdf_zoom_controls(&ctx, page_rect, interaction_blocked);
        self.focus_footnote_overlay(&ctx, page_rect);
        self.resize_side_panels(
            &ctx,
            sidebar_progress,
            assistant_progress,
            interaction_blocked,
        );
        self.menu(&ctx);
        self.selected_image_overlay(&ctx, page_rect);
        if !self.is_focus_mode()
            && !interaction_blocked
            && !floating_sidebar_visible
            && !self.preview_is_open()
            && !self.ui.overlay_visible()
        {
            self.selection_actions(&ctx, page_rect);
        }
        self.image_preview_overlay(&ctx);
        self.media_preview_overlay(&ctx);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.preview_is_open() {
            crate::app::window_chrome::block_drag(&ctx);
        }
        self.feedback(&ctx);
        self.pdf_toc_review(&ctx);

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let pointer_over_header = crate::app::window_chrome::state(&ctx).header_hovered;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let pointer_over_header = false;
        let now = Instant::now();
        let (pointer_pos, pointer_active) = ctx.input(|input| {
            let pos = input.pointer.hover_pos().or(input.pointer.interact_pos());
            let has_wheel_event = input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO
                )
            });
            let active = input.pointer.any_down()
                || input.pointer.any_pressed()
                || input.pointer.any_released()
                || input.smooth_scroll_delta != egui::Vec2::ZERO
                || has_wheel_event;
            (pos, active)
        });
        let pointer_moved = pointer_pos.is_some()
            && self
                .cursor_last_pos
                .is_none_or(|prev| prev != pointer_pos.unwrap());
        if pointer_active || pointer_moved || pointer_pos.is_none() || pointer_over_header {
            self.cursor_last_activity = now;
        }
        self.cursor_last_pos = pointer_pos;
        let idle_elapsed = now.saturating_duration_since(self.cursor_last_activity);
        let pointer_idle = pointer_pos.is_some() && idle_elapsed >= AUTO_HIDE_CURSOR_DELAY;
        let blocked = interaction_blocked
            || self.ui.overlay != ReaderOverlay::None
            || self.anchor_preview.is_some()
            || self.preview_is_open();
        let sidebar_visible = floating_sidebar_visible || self.ui.sidebar_motion.is_visible();
        let assistant_active =
            self.focus_assistant_popup_visible() || self.ui.assistant_panel.is_some();
        if !pointer_over_header
            && should_hide_reader_cursor(
                self.hide_cursor_in_focus_mode,
                pointer_idle,
                blocked,
                sidebar_visible,
                assistant_active,
            )
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        } else if self.hide_cursor_in_focus_mode
            && !pointer_over_header
            && pointer_pos.is_some()
            && !blocked
            && !sidebar_visible
            && !assistant_active
            && idle_elapsed < AUTO_HIDE_CURSOR_DELAY
        {
            ctx.request_repaint_after(AUTO_HIDE_CURSOR_DELAY - idle_elapsed);
        }

        self.show_anchor_preview(&ctx, page_rect);
        self.prepare_visible_images(&ctx);
        ReaderFramePlan {
            rect: page_rect,
            scene_id: self.scene_id,
            scene_revision: self.scene_revision,
            content_left: self.preview_content_left(if self.is_scroll_mode() {
                page_rect.width()
            } else {
                self.reader.viewport().width as f32
            }),
            preview_left: self.preview_content_left(page_rect.width()),
            reflow_pending: self.semantic_layout.pending_viewport.is_some(),
            live_resize_preview: self.is_scroll_mode(),
            background: peniko::Color::from_rgba8(
                background.red,
                background.green,
                background.blue,
                background.alpha,
            ),
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "scroll layout, viewport synchronization, and its controls share one egui frame"
    )]
    pub(in crate::reader) fn scroll_content(
        &mut self,
        ui: &mut egui::Ui,
        size: Vec2,
        page_texture: Option<ReaderPageTexture>,
        background: Color32,
        interaction_blocked: bool,
    ) -> Rect {
        let pdf_scale=if self.pdf_zoom_enabled() {self.pdf_zoom.transform.scale} else {1.0};
        let source_height=size.y/pdf_scale;
        if self.semantic_layout.chat_selection_reflow.is_some() {
            let wheel_over_page = ui.rect_contains_pointer(ui.max_rect())
                && ui.input(|input| input.smooth_scroll_delta.y.abs() > f32::EPSILON);
            if self.pending_keyboard_scroll_delta.abs() > f32::EPSILON || wheel_over_page {
                self.cancel_chat_selection_reflow();
            }
        }
        self.retain_viewport_reflow_anchor(size, ui.ctx().pixels_per_point());
        let layout = match self.current_scroll_layout() {
            Ok(layout) => layout,
            Err(error) => {
                self.error = Some(format!("生成滑动章节失败：{error}"));
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                ui.painter().rect_filled(rect, 0.0, background);
                return rect;
            }
        };
        let restoring = self.scroll_target_position.is_some()
            || self.scroll_target_source.is_some()
            || self.pending_reading_unit_entry.is_some()
            || self.focus_reflow_anchor.is_some()
            || self.pdf_zoom.preserve_next_scroll && self.pdf_zoom.scroll_target.is_some();
        let rebuild_focus_units = self.is_focus_mode() && self.focus_units.is_empty();
        if rebuild_focus_units {
            self.rebuild_focus_units(&layout);
            if let Some(direction) = self.pending_reading_unit_entry
                && !self.focus_units.is_empty()
            {
                self.focus_unit_index = match direction {
                    PageDirection::Previous => self.focus_units.len() - 1,
                    PageDirection::Next => 0,
                };
                self.focus_anchor = self
                    .focus_units
                    .get(self.focus_unit_index)
                    .map(|unit| unit.range.start.clone());
                self.sync_focus_chat_session();
                self.sync_focus_selected_image();
            }
            // The page texture handed to this UI pass was rendered before the
            // newly selected focus unit existed. Schedule one more frame so the
            // rebuilt image underlay and complete paragraph overlay become the
            // texture that is actually presented, even when no animation follows.
            ui.ctx().request_repaint();
        }
        if self.is_focus_mode() && self.resize_focus_lists(size.y) {
            self.refresh_thought_popup(None);
            ui.ctx().request_repaint();
        }
        let mut scroll_area = egui::ScrollArea::vertical()
            .id_salt("reader-section-scroll")
            .max_height(size.y)
            .auto_shrink([false, false]);
        if self.is_focus_mode() {
            // Focus mode maps wheel and keyboard input to reading-unit navigation,
            // but the visible scrollbar must remain directly interactive.
            scroll_area = scroll_area.scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR);
        }
        if rebuild_focus_units || (self.is_focus_mode() && self.scroll_viewport.is_none()) {
            let restored = self.restore_focus_reflow_anchor(&layout, size.y);
            if restored.is_some() {
                // This offset already includes the new viewport's focus
                // padding. Do not schedule another height correction below.
                self.scroll_viewport = None;
            }
            #[cfg(debug_assertions)]
            if restored.is_some() {
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::unique("reader-reflow-trace-frames"), 8_u8)
                });
            }
            self.focus_target_offset = restored.or_else(|| self.focus_unit_target_offset(size.y));
            self.ui.focus_scroll_motion = None;
        }
        if let Some(motion) = self.ui.focus_scroll_motion {
            let offset = motion.focus_scroll_offset(ui.pixels_per_point() * pdf_scale);
            scroll_area = scroll_area.vertical_scroll_offset(offset * pdf_scale);
        } else if let Some(target) = self.focus_target_offset.take() {
            scroll_area = scroll_area.vertical_scroll_offset(target * pdf_scale);
        }
        if self.is_focus_mode() {
            self.scroll_target_position = None;
            self.pending_reading_unit_entry = None;
        } else if let Some(direction) = self.pending_reading_unit_entry.take() {
            self.scroll_target_position = None;
            self.scroll_target_source = None;
            let offset = match direction {
                PageDirection::Previous => (layout.content_height - source_height).max(0.0),
                PageDirection::Next => 0.0,
            };
            scroll_area = scroll_area.vertical_scroll_offset(offset * pdf_scale);
        } else if let Some(offset) = self.chat_selection_scroll_offset(&layout, source_height)
            .or_else(|| self.restore_classic_reflow_anchor(&layout, size.y))
        {
            // The reflow restores an exact reading or selection position.
            self.scroll_target_position = None;
            self.scroll_target_source = None;
            self.focus_reflow_anchor = None;
            scroll_area = scroll_area.vertical_scroll_offset(offset * pdf_scale);
            if let Some(anchor) = &mut self.semantic_layout.viewport_anchor {
                anchor.viewport = super::ScrollViewportState {
                    offset_y: offset,
                    size: Vec2::new(size.x, source_height),
                };
            }
        } else if let Some(target) = self.scroll_target_source.take()
            && let Some(top) = layout.source_top(&target)
        {
            self.scroll_target_position = None;
            scroll_area = scroll_area.vertical_scroll_offset(top * pdf_scale);
        } else if let Some(target) = self.scroll_target_position.take()
            && let Some(top) = layout.page_top(target)
        {
            let first = layout.pages.first().map(|entry| entry.position);
            let target_offset = if first == Some(target) { 0.0 } else { top };
            scroll_area = scroll_area.vertical_scroll_offset(target_offset * pdf_scale);
        }

        let preview_offset = self.viewport_preview_offset(source_height, layout.content_height);
        if let Some(offset) = preview_offset {
            // Setting an unchanged offset also cancels egui's kinetic/keyboard
            // scroll target. Classic mode must keep accepting input while a
            // background resize is pending.
            if self.is_focus_mode() || self.scroll_viewport
                .is_none_or(|viewport| (viewport.offset_y - offset).abs() > 0.1)
            {
                scroll_area = scroll_area.vertical_scroll_offset(offset * pdf_scale);
            }
            self.focus_target_offset = None;
            self.ui.focus_scroll_motion = None;
        }

        let pdf_restoring=self.pdf_zoom_enabled() && self.pdf_zoom.scroll_target.is_some();
        let pdf_preserving=pdf_restoring && self.pdf_zoom.preserve_next_scroll;
        if pdf_restoring {
            let target=self.pdf_zoom.scroll_target.take().unwrap();
            scroll_area=scroll_area.vertical_scroll_offset(target*pdf_scale);
            self.pdf_zoom.transform.offset[1]=0.;
        }
        let mut page_rect = Rect::NOTHING;
        let keyboard_scroll_delta = std::mem::take(&mut self.pending_keyboard_scroll_delta);
        let scroll_output = scroll_area.show_viewport(ui, |ui, viewport| {
            // `viewport` is in document coordinates: max.y - min.y loses
            // precision at large scroll offsets. The screen-space clip stays
            // stable and must also supply the size used by navigation/reflow.
            let visible_rect = ui.clip_rect();
            let viewport_size = Vec2::new(viewport.width(), visible_rect.height());
            ui.set_width(viewport_size.x);
            let content_padding = self.scroll_content_padding(viewport_size.y);
            let scroll_content_height = if self.is_focus_mode() {
                focus_scroll_content_height(layout.content_height, viewport_size.y)
            } else {
                // A restore near the last line needs space until its neighbour arrives.
                let minimum = if layout.classic.is_some_and(|window| window.can_extend_after()) {
                    (viewport.min.y / pdf_scale).clamp(0.0, layout.content_height)
                } else {
                    0.0
                };
                layout.content_height.max(minimum + viewport_size.y / pdf_scale)
            };
            ui.set_height(scroll_content_height*pdf_scale);
            if keyboard_scroll_delta.abs() > f32::EPSILON {
                ui.scroll_with_delta(Vec2::new(0.0, keyboard_scroll_delta*pdf_scale));
            }
            // ScrollArea rounds the moving content origin to physical pixels. Rebuilding
            // the viewport from that rounded origin plus the unrounded logical offset
            // leaks the rounding residue into the page texture position and produces a
            // one-pixel wobble near the end of programmatic scrolling. Its clip rect is
            // already the stable viewport in screen coordinates.
            page_rect = visible_rect;
            let painter = ui.painter().with_clip_rect(visible_rect);
            painter.rect_filled(visible_rect, 0.0, background);
            if let Some(texture) = page_texture {
                painter.image(
                    texture.id,
                    texture.destination(
                        visible_rect,
                        self.preview_content_left(visible_rect.width()),
                    ),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            let response = ui.interact(
                visible_rect,
                ui.scope_id().with("scroll-reader-viewport"),
                egui::Sense::click_and_drag(),
            );
            if pdf_preserving { self.pdf_zoom.progress_lock=Some(viewport.min.y/pdf_scale); }
            let previous = self.scroll_viewport;
            self.update_scroll_viewport(
                ui.ctx(),
                super::ScrollViewportState {
                    offset_y: viewport.min.y/pdf_scale,
                    size: Vec2::new(viewport_size.x,viewport_size.y/pdf_scale),
                },
            );
            if !self.is_focus_mode() {
                self.track_scroll_progress(ui.ctx(), previous, restoring || preview_offset.is_some());
            }
            if !self.is_focus_mode()
                && preview_offset.is_some_and(|expected| {
                    (viewport.min.y / pdf_scale - expected).abs() > 0.1
                })
            {
                self.rebase_classic_scroll_reflow();
            }
            #[cfg(debug_assertions)]
            {
                let remaining = ui.ctx().data_mut(|data| {
                    let id = egui::Id::unique("reader-reflow-trace-frames");
                    let remaining = data.get_temp::<u8>(id).unwrap_or(0);
                    data.insert_temp(id, remaining.saturating_sub(1));
                    remaining
                });
                if remaining > 0 {
                    crate::diagnostics::log(
                        "reader.reflow.frame",
                        &[
                            crate::diagnostics::Field::Usize("remaining", remaining as usize),
                            crate::diagnostics::Field::F32("offset", viewport.min.y),
                            crate::diagnostics::Field::F32("width", viewport_size.x),
                            crate::diagnostics::Field::F32("height", viewport_size.y),
                            crate::diagnostics::Field::Bool(
                                "motion",
                                self.ui.focus_scroll_motion.is_some(),
                            ),
                            crate::diagnostics::Field::U64("scene_revision", self.scene_revision),
                        ],
                    );
                }
            }
            let pdf_captured = self.pdf_canvas_input(&response, interaction_blocked);
            if !self.preview_is_open() && !interaction_blocked && !pdf_captured {
                self.pointer_interaction(&response);
                if self.is_focus_mode() {
                    self.focus_wheel_interaction(&response);
                } else {
                    self.scroll_boundary_wheel_interaction(&response, interaction_blocked);
                }
            }
        });
        if self.is_focus_mode() {
            self.focus_scrollbar_navigation(ui.ctx(), &scroll_output, size.y);
        } else {
            self.maintain_classic_scroll(ui, &layout, &scroll_output, pdf_scale);
        }
        page_rect
    }

    fn focus_scrollbar_navigation(
        &mut self,
        ctx: &egui::Context,
        output: &egui::scroll_area::ScrollAreaOutput<()>,
        viewport_height: f32,
    ) {
        let target_id = output.id.with("focus-scrollbar-target");
        let (primary_down, primary_clicked, primary_released) = ctx.input(|input| {
            (
                input.pointer.primary_down(),
                input.pointer.primary_clicked(),
                input.pointer.button_released(egui::PointerButton::Primary),
            )
        });
        let manipulating =
            output.state.vertical_scroll_bar_interacting() && (primary_down || primary_clicked);
        if manipulating
            && let Some(index) = focus_unit_index_for_scroll_offset(
                self.focus_units.iter().map(|unit| unit.rect),
                output.state.unclamped_offset().y,
                viewport_height,
            )
            && let Some(target_offset) = self
                .focus_units
                .get(index)
                .map(|unit| unit.target_offset(viewport_height))
        {
            // The native scroll bar supplies a continuous offset. Quantize its
            // state to the nearest focus unit so dragging the handle previews
            // whole paragraphs instead of leaving the reader between them.
            let mut state = output.state;
            state.set_offset(Vec2::new(state.unclamped_offset().x, target_offset));
            state.store(ctx, output.id);
            self.ui.focus_scroll_motion = None;
            self.focus_target_offset = None;
            let changed = self
                .scroll_viewport
                .is_none_or(|viewport| (viewport.offset_y - target_offset).abs() > 0.1);
            self.scroll_viewport = Some(super::ScrollViewportState {
                offset_y: target_offset,
                size: output.inner_rect.size(),
            });
            if changed {
                self.bump_scene_revision();
            }
            ctx.data_mut(|data| data.insert_temp(target_id, index));
            ctx.request_repaint();
        }

        if primary_released {
            if let Some(index) = ctx.data_mut(|data| data.remove_temp::<usize>(target_id)) {
                self.select_focus_unit(index);
            }
        } else if !primary_down && !primary_clicked {
            ctx.data_mut(|data| data.remove_temp::<usize>(target_id));
        }
    }

    fn show_side_panels(&mut self, root_ui: &mut egui::Ui) -> (f32, f32) {
        let viewport_width = root_ui.ctx().content_rect().width();
        if self.is_focus_mode()
            && self.assistant_is_docked()
            && self.ui.assistant_panel.is_some()
            && focus_assistant_sidebar_width(viewport_width, self.ui.assistant_width).is_none()
        {
            self.close_assistant_panel();
            // There is no room to paint the closing panel in this viewport.
            self.ui.assistant_motion = super::Motion::settled(0.0);
            self.ui.assistant_panel = None;
        }
        let sidebar_progress = self.ui.sidebar_motion.value.clamp(0.0, 1.0);
        let assistant_progress = self.ui.assistant_motion.value.clamp(0.0, 1.0);
        let sidebar_consumes_width =
            !self.is_focus_mode() && self.ui.sidebar_pinned && sidebar_progress > 0.001;
        let assistant_consumes_width =
            self.assistant_is_docked() && self.ui.assistant_panel.is_some();
        let (sidebar_width, mut assistant_width) = constrained_panel_widths(
            viewport_width,
            self.ui.sidebar_width,
            self.ui.assistant_width,
            sidebar_consumes_width,
            assistant_consumes_width,
        );
        // A narrow window constrains this frame, not the user's preferred width.
        self.ui.sidebar_display_width = sidebar_width;
        if self.is_focus_mode() {
            assistant_width =
                focus_assistant_sidebar_width(viewport_width, self.ui.assistant_width)
                    .unwrap_or(0.0);
        }
        if sidebar_consumes_width {
            egui::Panel::left("reader-sidebar")
                .exact_size(sidebar_width * sidebar_progress)
                .resizable(false)
                .show_separator_line(false)
                .frame(chrome::sidebar_frame(false))
                .show(root_ui, |ui| self.sidebar(ui));
        }
        if assistant_consumes_width {
            egui::Panel::right("reader-assistant")
                .exact_size(assistant_width)
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(ASSISTANT_SIDE_PADDING, 0)),
                )
                .show(root_ui, |ui| {
                    // Keep pagination at its final width. Slide the whole visual
                    // surface a short distance, so right-aligned actions stay in
                    // view instead of waiting for a full-width slide to finish.
                    let bounds = ui.max_rect();
                    let offset = Vec2::new(ASSISTANT_SLIDE_DISTANCE * (1.0 - assistant_progress), 0.0);
                    let panel = bounds.expand2(Vec2::new(f32::from(ASSISTANT_SIDE_PADDING), 0.0)).translate(offset);
                    let rect = bounds.translate(offset);
                    let clip = ui.clip_rect().intersect(panel);
                    let opacity = ui.opacity() * assistant_progress;
                    ui.expand_to_include_rect(bounds);
                    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    let ui = &mut content;
                    ui.set_clip_rect(clip);
                    if self.ui.assistant_motion.target < 0.5 || assistant_progress <= 0.001 {
                        ui.disable();
                    }
                    // Disabling closing controls must not add a second visual fade.
                    ui.set_opacity(opacity);
                    ui.painter().rect_filled(panel, 0.0, palette().background);
                    let header = Rect::from_min_size(
                        panel.min,
                        Vec2::new(panel.width(), TOOLBAR_HEIGHT),
                    );
                    // The header spans the panel frame, including both padding
                    // strips; only transcript/input content uses the inset layout.
                    ui.painter().rect_filled(header, 0.0, color32(self.reader.style().background));
                    if ui.is_enabled() && ui.rect_contains_pointer(ui.max_rect())
                        && ui.input(|input| input.pointer.any_pressed())
                    {
                        self.ui.assistant_keyboard_focus = true;
                    }
                    ui.push_id(self.chat.session_id, |ui| self.assistant(ui));
                });
        }
        (sidebar_progress, assistant_progress)
    }

    fn resize_side_panels(
        &mut self,
        ctx: &egui::Context,
        sidebar_progress: f32,
        assistant_progress: f32,
        interaction_blocked: bool,
    ) {
        if interaction_blocked {
            return;
        }
        let viewport = ctx.content_rect();
        let assistant_visible = self.assistant_is_docked()
            && self.ui.assistant_panel.is_some()
            && assistant_progress > 0.001;
        if sidebar_progress >= 0.999 {
            let assistant_reservation = if self.ui.sidebar_pinned && assistant_visible {
                self.ui.assistant_width
            } else {
                0.0
            };
            let sidebar_max = (viewport.width() - MIN_READER_CONTENT_WIDTH - assistant_reservation)
                .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
            if let Some(pointer_x) = panel_resize_pointer(
                ctx,
                "reader-sidebar-resize",
                viewport.left() + self.ui.sidebar_display_width,
                false,
            ) {
                self.ui.sidebar_width =
                    (pointer_x - viewport.left()).clamp(SIDEBAR_MIN_WIDTH, sidebar_max);
                ctx.request_repaint();
            }
        }
        if assistant_visible && assistant_progress >= 0.999 {
            let sidebar_reservation =
                if !self.is_focus_mode() && self.ui.sidebar_pinned && sidebar_progress > 0.001 {
                    self.ui.sidebar_display_width
                } else {
                    0.0
                };
            let minimum_reader_width = if self.is_focus_mode() {
                FOCUS_MIN_READER_WIDTH
            } else {
                MIN_READER_CONTENT_WIDTH
            };
            let assistant_max = (viewport.width() - minimum_reader_width - sidebar_reservation)
                .clamp(ASSISTANT_MIN_WIDTH, ASSISTANT_MAX_WIDTH);
            let assistant_width = self
                .ui
                .assistant_width
                .clamp(ASSISTANT_MIN_WIDTH, assistant_max);
            if let Some(pointer_x) = panel_resize_pointer(
                ctx,
                "reader-assistant-resize",
                viewport.right() - assistant_width,
                !self.ui.sidebar_pinned && sidebar_progress > 0.001,
            ) {
                self.ui.assistant_width =
                    (viewport.right() - pointer_x).clamp(ASSISTANT_MIN_WIDTH, assistant_max);
                ctx.request_repaint();
            }
        }
    }

    fn keyboard_shortcuts(&mut self, ctx: &egui::Context, interaction_blocked: bool) {
        if self.media_preview_keyboard(ctx) { return; }
        if !self.focus_body_accepts_shortcuts(interaction_blocked)
            || !ctx.input(|input| input.focused)
        {
            self.ui.focus_navigation_repeat.held = None;
        }
        // The image preview is above the chat, TOC and reader menus. Handle its
        // dismissal before any underlying panel can consume Escape.
        if self.image_preview.is_some() {
            if self.image_preview.as_ref().is_some_and(|preview| preview.motion.is_closing()) {
                return;
            }
            if self
                .image_preview
                .as_ref()
                .is_some_and(|p| p.copy_text.is_some())
                && self.formula_notes_shortcut_requested(ctx)
            {
                if let Some(preview) = &mut self.image_preview {
                    preview.notes_open = !preview.notes_open;
                }
                ctx.request_repaint();
                return;
            }
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                || (!ctx.text_edit_focused()
                    && ctx.input_mut(|input| {
                        self.shortcuts.focus_image_preview.consume(input)
                    }))
            {
                self.close_image_preview(ctx);
            } else if !ctx.text_edit_focused() {
                let step = ctx.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::Minus) {
                        -1.0
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Equals) {
                        1.0
                    } else {
                        0.0
                    }
                });
                if step != 0.0 {
                    if let Some(preview) = self.image_preview.as_mut() {
                        update_preview_zoom(
                            preview,
                            1.25_f32.powf(step),
                            crate::ui::overlay_rect(ctx).center(),
                            crate::ui::overlay_rect(ctx).center(),
                        );
                    }
                    ctx.request_repaint();
                }
            }
            return;
        }
        // Let the open selector handle navigation and Escape before the reading panel.
        if self.is_text_settings_open() && egui::Popup::is_any_open(ctx) {
            return;
        }
        if self.thought_popup_keyboard(ctx, interaction_blocked) {
            return;
        }
        if self.focus_image_preview_shortcut(ctx, interaction_blocked) {
            return;
        }
        if self.chat_panel_shortcut(ctx, interaction_blocked) {
            return;
        }
        if self.layout_shortcut(ctx, interaction_blocked) {
            return;
        }
        let focus_footnote_requested =
            self.focus_footnote_shortcut_requested(ctx, interaction_blocked);
        let escape_pressed = matches!(
            self.ui.overlay,
            ReaderOverlay::Menu | ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode
        )
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if reader_menu_close_requested(self.ui.overlay, escape_pressed) {
            if !self.panel.dismiss() {
                self.close_overlay();
            }
            return;
        }
        if self.is_focus_mode()
            && self.ui.focus_footnotes_visible
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.close_focus_footnotes();
            return;
        }
        if self.is_focus_mode()
            && !interaction_blocked
            && self.ui.focus_actions_visible
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.ui.focus_actions_visible = false;
            self.annotation_note_draft = None;
            ctx.memory_mut(egui::Memory::stop_text_input);
            return;
        }
        if !interaction_blocked
            && self.ui.sidebar_open
            && !self.ui.sidebar_pinned
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.set_sidebar_open(false);
            ctx.memory_mut(egui::Memory::stop_text_input);
            return;
        }
        if self.focus_footnote_shortcut(ctx, focus_footnote_requested) {
            return;
        }
        if self.focus_action_shortcut(ctx, interaction_blocked) {
            return;
        }
        if self.operation_shortcut(ctx, interaction_blocked) {
            return;
        }
        if !interaction_blocked
            && !self.ui.overlay_visible()
            && !ctx.text_edit_focused()
            && ctx.input_mut(|input| self.shortcuts.search.consume(input))
        {
            self.open_search();
            return;
        }
        if self.ui.focus_footnotes_visible {
            if interaction_blocked || ctx.text_edit_focused() {
                return;
            }
            let scroll_delta = ctx.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                    || self.is_focus_mode()
                        && self.shortcuts.previous_page_or_paragraph.consume(input)
                {
                    -ASSISTANT_KEYBOARD_SCROLL_STEP
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                    || self.is_focus_mode()
                        && self.shortcuts.next_page_or_paragraph.consume(input)
                {
                    ASSISTANT_KEYBOARD_SCROLL_STEP
                } else {
                    0.0
                }
            });
            if scroll_delta != 0.0 {
                self.ui.focus_footnote_scroll_delta += scroll_delta;
                ctx.request_repaint();
            }
            return;
        }
        if self.is_focus_mode()
            && !interaction_blocked
            && self.ui.assistant_panel.is_some()
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            if ctx.text_edit_focused() || self.ui.assistant_keyboard_focus {
                let (references, commands) =
                    self.assistant_suggestions(self.chat.task.is_pending());
                if active_suggestion_count(&references, &commands) > 0 {
                    self.chat.suggestions_dismissed = true;
                    ctx.request_repaint();
                    return;
                }
            }
            self.close_assistant_panel();
            ctx.memory_mut(egui::Memory::stop_text_input);
            return;
        }
        if self.is_focus_mode()
            && !interaction_blocked
            && self.ui.assistant_panel.is_some()
            && self.current_chat_has_data()
            && (self.focus_assistant_popup_visible()
                || self.ui.assistant_keyboard_focus && !ctx.text_edit_focused())
            && !assistant_suggestions_active(
                &self.chat.input,
                self.chat.cursor_char_index,
                &self.chat.references,
            )
        {
            let scroll_delta = ctx.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    -ASSISTANT_KEYBOARD_SCROLL_STEP
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    ASSISTANT_KEYBOARD_SCROLL_STEP
                } else {
                    0.0
                }
            });
            if scroll_delta != 0.0 {
                self.chat.pending_keyboard_scroll_delta += scroll_delta;
                ctx.request_repaint();
                return;
            }
        }
        if self.toc_keyboard_shortcut(ctx, interaction_blocked) {
            return;
        }
        if self.focus_edge_shortcut(ctx, interaction_blocked) {
            return;
        }
        // Focus-mode reading shortcuts are handled before the generic keyboard-focus
        // guard so a stale TextEdit focus cannot intermittently swallow them.
        let space_is_repeat = ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        pressed: true,
                        repeat: true,
                        ..
                    }
                )
            })
        });
        if !space_is_repeat
            && self.focus_body_accepts_shortcuts(interaction_blocked)
            && ctx.input_mut(|input| self.shortcuts.focus_actions.consume(input))
        {
            self.ui.focus_actions_visible = !self.ui.focus_actions_visible;
            if !self.ui.focus_actions_visible {
                self.annotation_note_draft = None;
            }
            ctx.memory_mut(egui::Memory::stop_text_input);
            return;
        }
        let visible_focus_editor = self.is_focus_mode()
            && (self.ui.assistant_panel.is_some() || self.annotation_note_draft.is_some());
        if interaction_blocked
            || (ctx.egui_wants_keyboard_input()
                && (!self.is_focus_mode() || visible_focus_editor || self.ui.sidebar_open))
            || self.ui.overlay_visible()
            || self.preview_is_open()
        {
            return;
        }
        // The focus-mode sidebar is a floating interaction layer. While it is open,
        // navigation keys belong to its scrollable content and must never advance the
        // active paragraph or section underneath it.
        if self.is_focus_mode() && self.ui.sidebar_open {
            return;
        }
        self.reading_navigation_shortcuts(ctx);
    }

    fn toc_keyboard_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if interaction_blocked
            || !self.ui.sidebar_open
            || self.ui.sidebar_tab != SidebarTab::Toc
            || !toc_keyboard_navigation_enabled(self.is_focus_mode(), self.ui.sidebar_pinned)
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.annotation_note_draft.is_some()
            || ctx.text_edit_focused()
        {
            return false;
        }
        let action = ctx.input_mut(|input| {
            if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                Some(TocKeyboardAction::Previous)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                Some(TocKeyboardAction::Next)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight) {
                Some(TocKeyboardAction::Expand)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                Some(TocKeyboardAction::Collapse)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                Some(TocKeyboardAction::Activate)
            } else {
                None
            }
        });
        let Some(action) = action else {
            return false;
        };
        let row_indices = self.visible_toc_row_indices();
        let active_row = self.snapshot.active_toc_id.as_ref().and_then(|active| {
            row_indices.iter().position(|&index| {
                self.reader.toc_items().get(index).map(|row| &row.id) == Some(active)
            })
        });
        match action {
            TocKeyboardAction::Previous | TocKeyboardAction::Next => {
                self.ui.toc_keyboard_row = next_toc_keyboard_row(
                    self.ui.toc_keyboard_row,
                    active_row,
                    row_indices.len(),
                    if action == TocKeyboardAction::Previous {
                        PageDirection::Previous
                    } else {
                        PageDirection::Next
                    },
                );
            }
            TocKeyboardAction::Expand | TocKeyboardAction::Collapse => {
                let focused_row = self
                    .ui
                    .toc_keyboard_row
                    .filter(|&row| row < row_indices.len())
                    .or(active_row);
                self.ui.toc_keyboard_row = focused_row;
                let item = focused_row
                    .and_then(|row| row_indices.get(row))
                    .and_then(|&index| self.reader.toc_items().get(index))
                    .map(|item| {
                        (
                            item.id.clone(),
                            item.has_children,
                            self.ui.expanded_toc.contains(&item.id),
                        )
                    });
                if let Some((id, has_children, expanded)) = item
                    && let Some(target) = toc_expansion_target(action, has_children, expanded)
                {
                    if target {
                        self.ui.expanded_toc.insert(id);
                    } else {
                        self.ui.expanded_toc.remove(&id);
                    }
                }
            }
            TocKeyboardAction::Activate => {
                let focused_row = self
                    .ui
                    .toc_keyboard_row
                    .filter(|&row| row < row_indices.len())
                    .or(active_row);
                self.ui.toc_keyboard_row = focused_row;
                let target = focused_row
                    .and_then(|row| row_indices.get(row))
                    .and_then(|&index| self.reader.toc_items().get(index))
                    .and_then(|item| {
                        item.target
                            .as_ref()
                            .map(|target| (item.id.clone(), target.clone()))
                    });
                if let Some((id, target)) = target {
                    self.go_to_toc(&id, &target);
                }
            }
        }
        ctx.request_repaint();
        true
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "page geometry is GPU-bounded"
    )]
    pub(super) fn focus_image_preview_shortcut(
        &mut self,
        ctx: &egui::Context,
        interaction_blocked: bool,
    ) -> bool {
        if !self.is_focus_mode()
            || interaction_blocked
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.focus_assistant_popup_visible()
            || (self.ui.assistant_panel.is_some() && self.ui.assistant_keyboard_focus)
            || self.annotation_note_draft.is_some()
            || ctx.text_edit_focused()
            || !supports_image_preview(self.format, self.pdf_ocr.mode)
        {
            return false;
        }
        if !ctx.input_mut(|input| self.shortcuts.focus_image_preview.consume(input)) {
            return false;
        }
        if self.open_current_media_preview(ctx) { return true; }
        if self.open_focus_reference_preview(ctx) { return true; }
        if !(self.current_focus_unit_is_image() || self.focus_units.get(self.focus_unit_index).is_some_and(|unit| unit.media_key.is_some())) {
            return true;
        }
        if let Some(unit) = self.focus_units.get(self.focus_unit_index)
            && let Some(key) = unit.media_key.clone()
        {
            self.open_media_preview(ctx, unit.range.clone(), key);
            return true;
        }
        let ranges = self.focus_units[self.focus_unit_index].paint_ranges.clone();
        let hit = self.current_scroll_layout().ok().and_then(|layout| {
            layout.pages.iter().find_map(|page| {
                page.page.image_source_rects(&ranges).first().map(|rect| {
                    (
                        page.position,
                        rect.center().x as f32,
                        rect.center().y as f32,
                    )
                })
            })
        });
        if let Some((position, x, y)) = hit {
            match self.reader.image_at_page(position, x, y) {
                Ok(Some(image)) => {
                    self.open_reader_image_preview(ctx, image);
                }
                Err(error) => self.error = Some(format!("打开图片预览失败：{error}")),
                Ok(None) => {}
            }
        }
        true
    }

    pub(super) fn formula_notes_shortcut_requested(&mut self, ctx: &egui::Context) -> bool {
        if ctx.text_edit_focused() || !ctx.input(|i| i.focused) {
            self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
            return false;
        }
        let bindings = self.shortcuts.focus_footnotes.clone();
        let bare_alt = bindings
            .iter()
            .copied()
            .find(|shortcut| is_bare_left_alt_shortcut(*shortcut));
        let tap = if let Some(shortcut) = bare_alt {
            ctx.input(|i| {
                modifier_tap_triggered(
                    &mut self.ui.focus_footnote_modifier_tap,
                    &i.raw.events,
                    shortcut.logical_key,
                )
            })
        } else {
            self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
            false
        };
        tap || ctx.input_mut(|i| {
            bindings
                .iter()
                .filter(|shortcut| !is_bare_left_alt_shortcut(**shortcut))
                .any(|shortcut| crate::preferences::consume_exact_shortcut(i, shortcut))
        })
    }

    fn focus_footnote_shortcut_requested(
        &mut self,
        ctx: &egui::Context,
        interaction_blocked: bool,
    ) -> bool {
        let context_active = self.is_focus_mode()
            && !interaction_blocked
            && !self.ui.overlay_visible()
            && !self.ui.sidebar_open
            && !self.preview_is_open()
            && !self.focus_assistant_popup_visible()
            && self.annotation_note_draft.is_none()
            && !ctx.text_edit_focused();
        if !context_active {
            self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
            return false;
        }

        let bindings = self.shortcuts.focus_footnotes.clone();
        let bare_alt = bindings
            .iter()
            .copied()
            .find(|shortcut| is_bare_left_alt_shortcut(*shortcut));
        let tap = if let Some(shortcut) = bare_alt {
            ctx.input(|input| {
                modifier_tap_triggered(
                    &mut self.ui.focus_footnote_modifier_tap,
                    &input.raw.events,
                    shortcut.logical_key,
                )
            })
        } else {
            self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
            false
        };
        tap || ctx.input_mut(|input| {
            bindings
                .iter()
                .filter(|shortcut| !is_bare_left_alt_shortcut(**shortcut))
                .any(|shortcut| crate::preferences::consume_exact_shortcut(input, shortcut))
        })
    }

    fn focus_footnote_shortcut(&mut self, ctx: &egui::Context, requested: bool) -> bool {
        if !requested {
            return false;
        }
        if self.ui.focus_footnotes_visible {
            self.close_focus_footnotes();
            return true;
        }
        if self.toggle_focused_formula_notes(ctx) { return true; }
        let can_open = self.focus_units.get(self.focus_unit_index)
            .is_some_and(|unit| !unit.popup_footnotes().is_empty());
        if can_open {
            self.ui.focus_footnotes_visible = true;
            self.ui.focus_footnote_scroll_delta = 0.0;
            self.ui.focus_actions_visible = false;
            self.cancel_text_selection();
            ctx.memory_mut(egui::Memory::stop_text_input);
            ctx.request_repaint();
        }
        true
    }

    fn close_focus_footnotes(&mut self) {
        self.citation_popup_target = None;
        self.set_active_footnote_reference(None);
        self.ui.focus_footnotes_visible = false;
        self.ui.focus_footnote_scroll_delta = 0.0;
        self.classic_footnotes.clear();
        self.classic_footnote_anchor_y = None;
        self.classic_footnote_overlay_rect = None;
    }

    fn set_active_footnote_reference(
        &mut self,
        reference: Option<(rebook_publication::SourceRange, u32)>,
    ) {
        if self.active_footnote_reference != reference {
            self.active_footnote_reference = reference;
            // A UI repaint alone can reuse the previous GPU reader texture.
            self.bump_scene_revision();
        }
    }

    fn operation_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if interaction_blocked
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.annotation_note_draft.is_some()
            || ctx.text_edit_focused()
        {
            return false;
        }
        let action = ctx.input_mut(|input| {
            if self.shortcuts.toggle_translation.consume(input) {
                Some(0)
            } else if self.shortcuts.return_to_shelf.consume(input) {
                Some(1)
            } else {
                None
            }
        });
        match action {
            Some(0) => self.toggle_translation(),
            Some(1) => self.request_exit(),
            Some(_) => unreachable!(),
            None => return false,
        }
        true
    }

    fn layout_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if interaction_blocked
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.annotation_note_draft.is_some()
        {
            return false;
        }
        let typing = ctx.text_edit_focused();
        let action = ctx.input_mut(|input| {
            if !typing && self.shortcuts.toggle_left_sidebar.consume(input) {
                Some(0)
            } else if self.shortcuts.toggle_right_sidebar.consume(input) {
                Some(1)
            } else {
                None
            }
        });
        match action {
            Some(0) => self.set_sidebar_open(!self.ui.sidebar_open),
            Some(1) => {
                self.toggle_assistant_panel(AssistantPanel::Chat);
                ctx.memory_mut(egui::Memory::stop_text_input);
            }
            Some(_) => unreachable!(),
            None => return false,
        }
        true
    }

    fn focus_edge_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if !self.focus_body_accepts_shortcuts(interaction_blocked) {
            return false;
        }
        let edge = ctx.input_mut(|input| {
            if self.shortcuts.focus_first_paragraph.consume(input) {
                Some(false)
            } else if self.shortcuts.focus_last_paragraph.consume(input) {
                Some(true)
            } else {
                None
            }
        });
        let Some(last) = edge else {
            return false;
        };
        self.ui.focus_navigation_repeat.held = None;
        if let Some(index) = focus_edge_index(self.focus_units.len(), last) {
            // Focus units already represent semantic blocks, including quotes,
            // tables and figures; do not derive targets from visual text lines.
            self.select_focus_unit(index);
            self.focus_overflow_origin = None;
            if let Some(target) = self
                .scroll_viewport
                .and_then(|viewport| self.focus_unit_target_offset(viewport.size.y))
            {
                self.animate_focus_scroll_to(target);
            }
            ctx.memory_mut(egui::Memory::stop_text_input);
            ctx.request_repaint();
        }
        true
    }

    /// Tab summons the chat panel in both reading modes. Focus mode opens it
    /// on the focused paragraph; the classic mode keeps the book's own
    /// conversation and whatever paragraph references a click attached.
    fn chat_panel_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if interaction_blocked
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.annotation_note_draft.is_some()
        {
            return false;
        }
        let open = self.focus_assistant_popup_visible() && self.ui.assistant_motion.target > 0.5;
        let input_focused = ctx.text_edit_focused();
        // A field outside the composer keeps Tab for itself; the composer
        // hands it to this shortcut through the suggestion check below.
        if input_focused
            && self
                .chat
                .composer_id
                .is_none_or(|id| !ctx.memory(|memory| memory.has_focus(id)))
        {
            return false;
        }
        let suggestions_active = if self.ui.assistant_panel.is_some() && input_focused {
            let (references, commands) = self.assistant_suggestions(self.chat.task.is_pending());
            active_suggestion_count(&references, &commands) > 0
        } else {
            false
        };
        if suggestions_active && ctx.input(|input| input.key_pressed(egui::Key::Tab)) {
            // The composer owns completion Tab; cancel egui's pending native
            // focus traversal while leaving the key event for completion.
            ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }
        let Some(action) = ctx.input_mut(|input| {
            focus_chat_shortcut_action(
                input,
                &self.shortcuts.focus_chat,
                self.ui.assistant_panel.is_some() && self.ui.assistant_motion.target > 0.5,
                suggestions_active,
            )
        }) else {
            return false;
        };
        // Consuming the key doesn't cancel the focus direction that egui
        // scheduled at the start of this pass, including on key repeats.
        ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        if action != FocusChatShortcutAction::IgnoreRepeat {
            self.ui.focus_navigation_repeat.held = None;
            self.ui.focus_actions_visible = false;
            let has_classic_selection = !self.is_focus_mode()
                && !input_focused
                && self.selection_toolbar_visible
                && self
                    .selection
                    .as_ref()
                    .is_some_and(|selection| !selection.text.trim().is_empty());
            if has_classic_selection {
                self.quote_selection_to_chat();
            } else if self.assistant_is_docked() && self.ui.assistant_panel.is_some() && self.ui.assistant_motion.target > 0.5 {
                if input_focused {
                    self.ui.assistant_keyboard_focus = false;
                    self.chat.move_cursor_to_end = false;
                    ctx.memory_mut(egui::Memory::stop_text_input);
                } else {
                    self.close_focus_footnotes();
                    self.open_assistant_panel(AssistantPanel::Chat);
                }
            } else if action == FocusChatShortcutAction::Close && open {
                self.close_assistant_panel();
                ctx.memory_mut(egui::Memory::stop_text_input);
            } else if self.is_focus_mode() {
                self.close_focus_footnotes();
                self.ui.assistant_presentation = super::AssistantPresentation::Popup;
                self.attach_current_focus_reference();
                self.open_focus_assistant();
            } else {
                self.toggle_assistant_panel(AssistantPanel::Chat);
                ctx.memory_mut(egui::Memory::stop_text_input);
            }
            ctx.request_repaint();
        }
        true
    }

    fn reading_navigation_shortcuts(&mut self, ctx: &egui::Context) {
        if self.is_focus_mode() {
            let (
                extend_previous,
                extend_next,
                previous_unit,
                previous_unit_fresh,
                next_unit,
                next_unit_fresh,
                previous_section,
                next_section,
                previous_held,
                next_held,
            ) = ctx.input_mut(|input| {
                let previous_unit_fresh = self
                    .shortcuts
                    .previous_page_or_paragraph
                    .iter()
                    .any(|shortcut| shortcut_has_fresh_press(input, shortcut));
                let next_unit_fresh = self
                    .shortcuts
                    .next_page_or_paragraph
                    .iter()
                    .any(|shortcut| shortcut_has_fresh_press(input, shortcut));
                (
                    self.shortcuts.focus_extend_selection_previous.consume(input),
                    self.shortcuts.focus_extend_selection_next.consume(input),
                    self.shortcuts.previous_page_or_paragraph.consume(input),
                    previous_unit_fresh,
                    self.shortcuts.next_page_or_paragraph.consume(input),
                    next_unit_fresh,
                    self.shortcuts.previous_section.consume(input),
                    self.shortcuts.next_section.consume(input),
                    self.shortcuts.previous_page_or_paragraph.iter().any(|s| {
                        input.key_down(s.logical_key) && input.modifiers.matches_logically(s.modifiers)
                    }),
                    self.shortcuts.next_page_or_paragraph.iter().any(|s| {
                        input.key_down(s.logical_key) && input.modifiers.matches_logically(s.modifiers)
                    }),
                )
            });
            let fresh = previous_unit && previous_unit_fresh || next_unit && next_unit_fresh;
            let direction = if previous_unit && previous_unit_fresh {
                Some(PageDirection::Previous)
            } else if next_unit && next_unit_fresh {
                Some(PageDirection::Next)
            } else {
                self.ui
                    .focus_navigation_repeat
                    .held
                    .map(|(direction, _)| direction)
                    .filter(|direction| match direction {
                        PageDirection::Previous => previous_held,
                        PageDirection::Next => next_held,
                    })
            };
            let now = Instant::now();
            if extend_previous {
                self.ui.focus_navigation_repeat.held = None;
                self.extend_focus_selection(PageDirection::Previous);
            } else if extend_next {
                self.ui.focus_navigation_repeat.held = None;
                self.extend_focus_selection(PageDirection::Next);
            } else if previous_section {
                self.ui.focus_navigation_repeat.held = None;
                self.go_to_adjacent_section(PageDirection::Previous);
            } else if next_section {
                self.ui.focus_navigation_repeat.held = None;
                self.go_to_adjacent_section(PageDirection::Next);
            } else if self.ui.focus_navigation_repeat.poll(direction, fresh, now) {
                let direction = direction.unwrap();
                self.cancel_text_selection();
                if !self.scroll_within_tall_focus_unit(direction) {
                    self.move_focus_unit(direction);
                }
            }
            if let Some((_, next)) = self.ui.focus_navigation_repeat.held {
                ctx.request_repaint_after(next.saturating_duration_since(now));
            }
            return;
        }
        if self.is_scroll_mode() {
            self.scroll_navigation_shortcuts(ctx);
            return;
        }
        let action = ctx.input_mut(|input| {
            let left = self.shortcuts.previous_section.consume(input);
            let up = self.shortcuts.previous_page_or_paragraph.consume(input);
            let page_up = crate::preferences::consume_exact_shortcut(
                input,
                &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::PageUp),
            );
            let right = self.shortcuts.next_section.consume(input);
            let down = self.shortcuts.next_page_or_paragraph.consume(input);
            let page_down = crate::preferences::consume_exact_shortcut(
                input,
                &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::PageDown),
            );
            let space = crate::preferences::consume_exact_shortcut(
                input,
                &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::Space),
            );
            classic_navigation_action(left, right, up, down, page_up, page_down, space)
        });
        match action {
            Some(ClassicNavigationAction::PreviousReadingUnit) => {
                self.go_to_adjacent_section(PageDirection::Previous);
            }
            Some(ClassicNavigationAction::NextReadingUnit) => {
                self.go_to_adjacent_section(PageDirection::Next);
            }
            Some(ClassicNavigationAction::PreviousPage) => {
                self.turn_page(PageDirection::Previous);
            }
            Some(ClassicNavigationAction::NextPage) => {
                self.turn_page(PageDirection::Next);
            }
            None => {}
        }
    }

    fn scroll_navigation_shortcuts(&mut self, ctx: &egui::Context) {
        let (previous, next, up, down, page_up, page_down) = ctx.input_mut(|input| {
            (
                self.shortcuts.previous_section.consume(input),
                self.shortcuts.next_section.consume(input),
                self.shortcuts.previous_page_or_paragraph.consume(input),
                self.shortcuts.next_page_or_paragraph.consume(input),
                crate::preferences::consume_exact_shortcut(
                    input,
                    &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::PageUp),
                ),
                crate::preferences::consume_exact_shortcut(
                    input,
                    &egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::PageDown),
                ),
            )
        });
        if previous || next {
            self.go_to_adjacent_section(if previous {
                PageDirection::Previous
            } else {
                PageDirection::Next
            });
        } else if up || page_up {
            self.scroll_with_keyboard(PageDirection::Previous, page_up);
        } else if down || page_down {
            self.scroll_with_keyboard(PageDirection::Next, page_down);
        }
    }

    fn scroll_with_keyboard(&mut self, direction: PageDirection, page_step: bool) {
        let at_boundary = match direction {
            PageDirection::Previous => self.scroll_viewport.is_some_and(|viewport| {
                scroll_at_boundary(direction, viewport.offset_y, f32::INFINITY)
            }),
            PageDirection::Next => self
                .scroll_section
                .as_ref()
                .zip(self.scroll_viewport)
                .is_some_and(|(layout, viewport)| {
                    let padding = self.scroll_content_padding(viewport.size.y);
                    let max_offset =
                        (layout.content_height + padding * 2.0 - viewport.size.y).max(0.0);
                    scroll_at_boundary(direction, viewport.offset_y, max_offset)
                }),
        };
        let step = self.scroll_viewport.map_or(48.0, |viewport| {
            if page_step {
                viewport.size.y * 0.8
            } else {
                48.0
            }
        });
        let delta = match direction {
            PageDirection::Previous => step,
            PageDirection::Next => -step,
        };
        if !at_boundary {
            self.pending_keyboard_scroll_delta = delta;
        } else if self.defer_edge_scroll(direction, delta) && direction == PageDirection::Next {
            self.open_completion_page();
        }
    }

    fn focus_action_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        if !self.focus_body_accepts_actions(interaction_blocked) || ctx.text_edit_focused() {
            return false;
        }
        let action = ctx.input_mut(|input| {
            let fresh_highlight = self
                .shortcuts
                .focus_highlight
                .iter()
                .any(|shortcut| shortcut_has_fresh_press(input, shortcut));
            if self.shortcuts.focus_highlight.consume(input) {
                Some(if fresh_highlight { 0 } else { 3 })
            } else if self.shortcuts.focus_note.consume(input) {
                Some(1)
            } else if self.shortcuts.focus_structure.consume(input) {
                Some(2)
            } else {
                let fresh = self
                    .shortcuts
                    .focus_table_chart
                    .iter()
                    .any(|shortcut| shortcut_has_fresh_press(input, shortcut));
                if self.shortcuts.focus_table_chart.consume(input) {
                    Some(if fresh { 4 } else { 3 })
                } else {
                    None
                }
            }
        });
        match action {
            Some(0) if self.focus_has_annotatable_units() => {
                self.ui.focus_actions_visible = false;
                self.toggle_focus_highlight();
            }
            Some(1) if self.focus_has_annotatable_units() => {
                self.close_focus_footnotes();
                self.open_focus_thoughts_or_editor();
            }
            Some(2) if self.focus_has_structurable_units() => {
                self.ui.focus_actions_visible = false;
                self.toggle_current_focus_structure();
            }
            Some(4) => {
                self.visualize_current_block(ctx);
            }
            Some(_) => {}
            None => return false,
        }
        true
    }

    fn focus_body_accepts_shortcuts(&self, interaction_blocked: bool) -> bool {
        self.focus_body_accepts_actions(interaction_blocked) && !self.ui.focus_footnotes_visible
    }

    fn focus_body_accepts_actions(&self, interaction_blocked: bool) -> bool {
        self.is_focus_mode()
            && !interaction_blocked
            && !self.ui.overlay_visible()
            && !self.ui.sidebar_open
            && !self.preview_is_open()
            && !self.focus_assistant_popup_visible()
            && !(self.ui.assistant_panel.is_some() && self.ui.assistant_keyboard_focus)
            && self.annotation_note_draft.is_none()
            && self.thought_popup.is_none()
    }

    fn focus_wheel_interaction(&mut self, response: &egui::Response) {
        if self.ui.focus_footnotes_visible
            || self.ui.sidebar_open
            || self.focus_assistant_popup_visible() && self.current_chat_has_data()
            || !response.hovered()
        {
            self.ui.focus_wheel.reset();
            return;
        }
        let direction = response.ctx.input(|input| {
            self.ui.focus_wheel.turn(
                &input.raw.events,
                Instant::now(),
                WHEEL_PAGE_THRESHOLD,
                WHEEL_TURN_COOLDOWN,
            )
        });
        let Some(direction) = direction else {
            return;
        };
        // This callback runs after scroll_content has already chosen the current
        // layout and painted its texture. Applying a cross-unit navigation here
        // lets the GPU observe the new reading unit before its focus units and
        // target offset are rebuilt, producing a one-frame flash of the new
        // section's first image. Defer the turn to the beginning of the next UI
        // frame, where it follows the same state order as keyboard navigation.
        self.pending_focus_wheel_turn = Some(direction);
        response.ctx.request_repaint();
        response.ctx.input_mut(|input| {
            input.smooth_scroll_delta.y = 0.0;
        });
    }

    fn scroll_boundary_wheel_interaction(
        &mut self,
        response: &egui::Response,
        interaction_blocked: bool,
    ) {
        let pointer_over_page = response
            .ctx
            .pointer_hover_pos()
            .is_some_and(|position| {
                response.rect.contains(position)
                    && response.ctx.layer_id_at(position).is_none_or(|layer| {
                        layer.order != egui::Order::Tooltip
                            && (self.thought_popup.is_none() || layer.id != thought_popup_id())
                    })
            });
        if interaction_blocked
            || !pointer_over_page
            || self.ui.overlay_visible()
            || self.ui.sidebar_open && !self.ui.sidebar_pinned
        {
            self.ui.wheel_accumulator = 0.0;
            return;
        }
        let delta = response.ctx.input(|input| {
            input
                .raw
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                        source,
                        ..
                    } if *source != egui::MouseWheelSource::Momentum && !modifiers.ctrl && !modifiers.command => Some(
                        delta.y
                            * match unit {
                                egui::MouseWheelUnit::Point => 1.0,
                                egui::MouseWheelUnit::Line => 50.0,
                                egui::MouseWheelUnit::Page => 240.0,
                            },
                    ),
                    _ => None,
                })
                .sum::<f32>()
        });
        let Some((layout, viewport)) = self.scroll_section.as_ref().zip(self.scroll_viewport)
        else {
            return;
        };
        let max_offset = (layout.content_height - viewport.size.y).max(0.0);
        let direction = if delta > 0.0 {
            Some(PageDirection::Previous)
        } else if delta < 0.0 {
            Some(PageDirection::Next)
        } else {
            None
        }
        .filter(|direction| scroll_at_boundary(*direction, viewport.offset_y, max_offset));
        let Some(direction) = direction else {
            self.ui.wheel_accumulator = 0.0;
            return;
        };
        if !self.defer_edge_scroll(direction, delta) || direction == PageDirection::Previous {
            self.ui.wheel_accumulator = 0.0;
            return;
        }
        if self.ui.wheel_accumulator.signum() != delta.signum() {
            self.ui.wheel_accumulator = 0.0;
        }
        self.ui.wheel_accumulator += delta;
        if self.ui.wheel_accumulator.abs() < WHEEL_PAGE_THRESHOLD {
            return;
        }
        let now = Instant::now();
        if self
            .ui
            .last_wheel_turn
            .is_some_and(|last| now.saturating_duration_since(last) < WHEEL_TURN_COOLDOWN)
        {
            return;
        }
        self.ui.wheel_accumulator = 0.0;
        self.ui.last_wheel_turn = Some(now);
        self.open_completion_page();
        response.ctx.input_mut(|input| {
            input.smooth_scroll_delta.y = 0.0;
        });
    }

    fn wheel_interaction(&mut self, response: &egui::Response, interaction_blocked: bool) {
        let pointer_over_page = response
            .ctx
            .pointer_hover_pos()
            .is_some_and(|position| {
                response.rect.contains(position)
                    && response.ctx.layer_id_at(position).is_none_or(|layer| {
                        layer.order != egui::Order::Tooltip
                            && (self.thought_popup.is_none() || layer.id != thought_popup_id())
                    })
            });
        let blocked = interaction_blocked
            || self.ui.overlay_visible()
            || self.preview_is_open()
            || self.pending_page_turn.is_some();
        if !page_wheel_input_allowed(pointer_over_page, blocked) {
            self.ui.wheel_accumulator = 0.0;
            return;
        }

        let delta = response.ctx.input(|input| {
            input
                .raw
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                        ..
                    } if !modifiers.ctrl && !modifiers.command => Some(
                        delta.y
                            * match unit {
                                egui::MouseWheelUnit::Point => 1.0,
                                egui::MouseWheelUnit::Line => 50.0,
                                egui::MouseWheelUnit::Page => 240.0,
                            },
                    ),
                    _ => None,
                })
                .sum::<f32>()
        });
        if delta.abs() <= f32::EPSILON {
            return;
        }
        if self.ui.wheel_accumulator.signum() != delta.signum() {
            self.ui.wheel_accumulator = 0.0;
        }
        self.ui.wheel_accumulator += delta;
        if self.ui.wheel_accumulator.abs() < WHEEL_PAGE_THRESHOLD {
            return;
        }

        let now = Instant::now();
        if self
            .ui
            .last_wheel_turn
            .is_some_and(|last| now.saturating_duration_since(last) < WHEEL_TURN_COOLDOWN)
        {
            return;
        }
        let direction = if self.ui.wheel_accumulator < 0.0 {
            PageDirection::Next
        } else {
            PageDirection::Previous
        };
        self.ui.wheel_accumulator = 0.0;
        self.ui.last_wheel_turn = Some(now);
        response.ctx.input_mut(|input| {
            input.smooth_scroll_delta.y = 0.0;
        });
        self.turn_page(direction);
    }

    fn toolbar_opacity(&self) -> f32 {
        if matches!(
            self.ui.overlay,
            ReaderOverlay::Menu | ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode
        ) {
            1.0
        } else if self.ui.toolbar_motion.value <= 0.02 {
            0.0
        } else {
            chrome::header_opacity(self.ui.toolbar_motion.value)
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn window_menu(&mut self, ctx: &egui::Context) {
        let toolbar_opacity = self.toolbar_opacity();
        if toolbar_opacity == 0.0 {
            return;
        }
        let screen = ctx.content_rect();
        let origin = Pos2::new(
            screen.right()
                - crate::app::window_chrome::reserve_width(ctx)
                - TOOLBAR_CONTROL_SIZE
                - 12.0,
            screen.top() + (TOOLBAR_HEIGHT - TOOLBAR_CONTROL_SIZE) * 0.5,
        );
        egui::Area::new(egui::Id::unique("reader-window-menu"))
            .fade_in(false)
            .order(egui::Order::Middle)
            .fixed_pos(origin)
            .constrain(false)
            .default_size(Vec2::splat(TOOLBAR_CONTROL_SIZE))
            .show(ctx, |ui| {
                ui.multiply_opacity(toolbar_opacity);
                if self.ui.opening_toolbar_pending {
                    chrome::dim_loading_controls(ui);
                }
                if icon_button(ui, Icon::Menu)
                    .action_tip(self.language.text("菜单", "Menu"))
                    .clicked()
                {
                    self.toggle_menu();
                }
            });
    }

    fn header_sidebar_toggles(
        &mut self,
        ctx: &egui::Context,
        page_rect: Rect,
        sidebar_progress: f32,
    ) {
        if self.focus_assistant_popup_visible() {
            return;
        }
        let toolbar_opacity = self.toolbar_opacity();
        let hovered = toolbar_opacity > 0.0;
        let screen = ctx.content_rect();
        let floating = !self.ui.sidebar_pinned && sidebar_progress > 0.001;
        let left = if floating {
            screen.left() + self.ui.sidebar_display_width * sidebar_progress
        } else {
            page_rect.left()
        };
        #[cfg(target_os = "macos")]
        let left = left.max(crate::app::window_chrome::left_edge(ctx));
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let menu_left = screen.right()
            - crate::app::window_chrome::reserve_width(ctx)
            - TOOLBAR_CONTROL_SIZE
            - 12.0;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let menu_left = page_rect.right() - TOOLBAR_CONTROL_SIZE - 12.0;
        let y = screen.top() + (TOOLBAR_HEIGHT - TOOLBAR_CONTROL_SIZE) * 0.5;
        let left_opacity = self.left_toolbar_opacity(sidebar_progress) * toolbar_opacity;
        if left_opacity > 0.02 {
            #[cfg(target_os = "macos")]
            let left_toggle_x = if left <= crate::app::window_chrome::left_edge(ctx) + 1.0 {
                (crate::app::window_chrome::left_edge(ctx) - 2.0).max(0.0)
            } else {
                left + f32::from(SIDEBAR_PADDING)
            };
            #[cfg(not(target_os = "macos"))]
            let left_toggle_x = if left <= 1.0 {
                8.0
            } else {
                left + f32::from(SIDEBAR_PADDING)
            };
            egui::Area::new(egui::Id::unique("reader-left-sidebar-toggle"))
                .fade_in(false)
                .order(egui::Order::Middle)
                .fixed_pos(Pos2::new(left_toggle_x, y))
                .constrain(false)
                .default_size(Vec2::splat(32.0))
                .show(ctx, |ui| {
                    ui.multiply_opacity(left_opacity);
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    if icon_button(ui, Icon::PanelLeft).action_tip(
                        crate::ui::ActionTip::shortcut(
                            if self.ui.sidebar_open {
                                self.language.text("收起左侧栏", "Close left sidebar")
                            } else {
                                self.language.text("展开左侧栏", "Open left sidebar")
                            },
                            &self.shortcuts.toggle_left_sidebar,
                        ),
                    )
                    .clicked()
                    {
                        self.set_sidebar_open(!self.ui.sidebar_open);
                    }
                });
        }
        let slots = chrome::toolbar_slots(
            page_rect.right(),
            menu_left,
            y,
            self.is_focus_mode(),
            self.pdf_ocr_toolbar_control_count(),
        );
        let text_button_left = slots.font;
        if hovered {
            let extra_rect = slots.extras;
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            crate::app::window_chrome::exclude(ctx, extra_rect);
            egui::Area::new(egui::Id::unique("reader-right-extra-controls"))
                .fade_in(false)
                .order(egui::Order::Middle)
                .fixed_pos(extra_rect.min)
                .constrain(false)
                .default_size(extra_rect.size())
                .show(ctx, |ui| {
                    ui.multiply_opacity(toolbar_opacity);
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = crate::ui::TOOLBAR_GAP;
                        self.pdf_ocr_toolbar_controls(ui);
                        if selectable_icon_button(ui, Icon::Languages, self.translation.enabled)
                            .action_tip(crate::ui::ActionTip::shortcut(
                                if self.translation.enabled {
                                    self.language.text("关闭翻译", "Turn translation off")
                                } else {
                                    self.language.text("开启翻译", "Turn translation on")
                                },
                                &self.shortcuts.toggle_translation,
                            ))
                            .clicked()
                        {
                            self.toggle_translation();
                        }
                    });
                });
        }
        if !self.is_focus_mode() && (hovered || self.ui.overlay == ReaderOverlay::SelectionMode) {
            let selection_button_left = slots.selection;
            let opacity = if self.ui.overlay == ReaderOverlay::SelectionMode {
                1.0
            } else {
                toolbar_opacity
            };
            egui::Area::new(egui::Id::unique("reader-selection-mode-toggle"))
                .fade_in(false)
                .order(egui::Order::Middle)
                .fixed_pos(Pos2::new(selection_button_left, y))
                .constrain(false)
                .default_size(Vec2::splat(TOOLBAR_CONTROL_SIZE))
                .show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    if selectable_icon_button(
                        ui,
                        Icon::TextSelect,
                        self.ui.overlay == ReaderOverlay::SelectionMode,
                    )
                    .action_tip(self.language.text("文字选择", "Text selection"))
                    .clicked()
                    {
                        if self.ui.overlay == ReaderOverlay::SelectionMode {
                            self.close_overlay();
                        } else {
                            self.set_overlay(ReaderOverlay::SelectionMode);
                        }
                    }
                });
        }
        if hovered || self.ui.overlay == ReaderOverlay::TextSettings {
            let opacity = if self.ui.overlay == ReaderOverlay::TextSettings {
                1.0
            } else {
                toolbar_opacity
            };
            egui::Area::new(egui::Id::unique("reader-text-settings-toggle"))
                .fade_in(false)
                .order(egui::Order::Middle)
                .fixed_pos(Pos2::new(text_button_left, y))
                .constrain(false)
                .default_size(Vec2::splat(TOOLBAR_CONTROL_SIZE))
                .show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    if selectable_icon_button(
                        ui,
                        Icon::FontSettings,
                        self.ui.overlay == ReaderOverlay::TextSettings,
                    )
                    .action_tip(self.language.text("设置排版", "Reading settings"))
                    .clicked()
                    {
                        if self.ui.overlay == ReaderOverlay::TextSettings {
                            self.close_overlay();
                        } else {
                            self.set_overlay(ReaderOverlay::TextSettings);
                        }
                    }
                });
        }
        if hovered || self.ui.assistant_panel.is_some() {
            let opacity = if self.ui.assistant_panel.is_some() {
                1.0
            } else {
                toolbar_opacity
            };
            egui::Area::new(egui::Id::unique("reader-right-sidebar-toggle"))
                .fade_in(false)
                .order(egui::Order::Middle)
                .fixed_pos(Pos2::new(
                    slots.sidebar,
                    y,
                ))
                .constrain(false)
                .default_size(Vec2::splat(TOOLBAR_CONTROL_SIZE))
                .show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    if icon_button(ui, Icon::PanelRight)
                        .action_tip(crate::ui::ActionTip::shortcut(
                            if self.assistant_is_docked() && self.ui.assistant_motion.target > 0.5 {
                                self.language.text("收起右侧栏", "Close right sidebar")
                            } else {
                                self.language.text("展开右侧栏", "Open right sidebar")
                            },
                            &self.shortcuts.toggle_right_sidebar,
                        ))
                        .clicked()
                    {
                        self.toggle_assistant_panel(AssistantPanel::Chat);
                    }
                });
        }
    }

    fn left_toolbar_opacity(&self, progress: f32) -> f32 {
        let progress = progress.clamp(0.0, 1.0);
        if self.is_focus_mode() || !self.ui.sidebar_pinned {
            chrome::header_opacity(1.0 - progress)
        } else {
            // Fade moving actions out before handing the header to the other
            // layout, then fade them back in as the panel reaches its endpoint.
            chrome::header_opacity((progress * 2.0 - 1.0).abs())
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, hover_blocked: bool) {
        let vertical_padding = ((TOOLBAR_HEIGHT - TOOLBAR_CONTROL_SIZE) / 2.0) as i8;
        let toolbar_width = ui.available_width();
        let hover_rect = Rect::from_min_size(
            ui.next_widget_position(),
            Vec2::new(toolbar_width, TOOLBAR_HEIGHT),
        );
        let content_left = self.toolbar_content_left(toolbar_width);
        let opacity = self.toolbar_opacity();
        let left_opacity = self.left_toolbar_opacity(self.ui.sidebar_motion.value) * opacity;
        let toolbar_actions_visible = opacity > 0.0;
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(0, vertical_padding))
            .show(ui, |ui| {
                ui.set_min_width(toolbar_width);
                ui.set_min_height(TOOLBAR_CONTROL_SIZE);
                ui.horizontal(|ui| {
                    if self.ui.opening_toolbar_pending {
                        chrome::dim_loading_controls(ui);
                    }
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let left_control_count = 2.0;
                    let left_controls_width = TOOLBAR_CONTROL_SIZE * left_control_count + crate::ui::TOOLBAR_GAP;
                    // Keep the first toolbar action clear of the sidebar divider (and aligned
                    // with the shelf sidebar toggle distance from traffic lights on macOS).
                    #[cfg(target_os = "macos")]
                    let button_left =
                        if hover_rect.left() <= crate::app::window_chrome::left_edge(ui.ctx()) + 1.0
                        {
                            0.0
                        } else {
                            f32::from(SIDEBAR_PADDING)
                        };
                    #[cfg(not(target_os = "macos"))]
                    let button_left = if hover_rect.left() <= 1.0 {
                        8.0
                    } else {
                        f32::from(SIDEBAR_PADDING)
                    };
                    ui.add_space(button_left);
                    if toolbar_actions_visible {
                        ui.scope(|ui| {
                            ui.multiply_opacity(left_opacity);
                            if left_opacity <= 0.02 { ui.set_invisible(); }
                            #[cfg(target_os = "macos")]
                            let toggle_slot = if hover_rect.left()
                                <= crate::app::window_chrome::left_edge(ui.ctx()) + 1.0
                            {
                                (TOOLBAR_CONTROL_SIZE - 2.0).max(0.0) + 2.0
                            } else {
                                crate::ui::TOOLBAR_STEP
                            };
                            #[cfg(not(target_os = "macos"))]
                            let toggle_slot = crate::ui::TOOLBAR_STEP;
                            ui.allocate_space(Vec2::new(toggle_slot, TOOLBAR_CONTROL_SIZE));
                            if icon_button(ui, Icon::ChevronLeft)
                                .action_tip(crate::ui::ActionTip::shortcut(
                                    self.language.text("返回", "Back"),
                                    &self.shortcuts.return_to_shelf,
                                ))
                                .clicked()
                            {
                                self.request_exit();
                            }
                        });
                    } else {
                        ui.allocate_space(Vec2::new(left_controls_width, TOOLBAR_CONTROL_SIZE));
                    }
                    ui.add_space((content_left - button_left - left_controls_width).max(0.0));
                    if toolbar_actions_visible {
                        ui.scope_builder(
                            egui::UiBuilder::new()
                                .id_salt("reader-toolbar-actions")
                                .layout(egui::Layout::right_to_left(egui::Align::Center)),
                            |ui| {
                                ui.add_space(12.0);
                                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                                if icon_button(ui, Icon::Menu)
                                    .action_tip(self.language.text("菜单", "Menu"))
                                    .clicked()
                                {
                                    self.toggle_menu();
                                }
                                if !self.is_focus_mode() {
                                    ui.allocate_space(Vec2::splat(TOOLBAR_CONTROL_SIZE));
                                }
                            },
                        );
                    }
                });
            });
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let hovered = crate::app::window_chrome::state(ui.ctx()).header_hovered;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let hovered = ui.ctx().input(|input| {
            input
                .pointer
                .hover_pos()
                .is_some_and(|position| hover_rect.contains(position))
        });
        if self.set_toolbar_hovered(hovered && !hover_blocked) {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
    }

    fn pdf_ocr_toolbar_control_count(&self) -> f32 {
        chrome::pdf_toolbar_control_count(Some(self.format))
    }

    fn pdf_ocr_toolbar_controls(&mut self, ui: &mut egui::Ui) {
        if self.format != rebook_formats::BookFormat::Pdf {
            return;
        }
        let native_pending = self.pdf_ocr.native_task.is_pending();
        let ocr_pending = self.pdf_ocr.task.is_pending();
        let pending = native_pending || ocr_pending;
        let prepare = ui
            .add_enabled_ui(
                !ocr_pending && !self.pdf_ocr.original_task.is_pending(),
                |ui| {
                    if pending {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::Vec2::splat(32.0), egui::Sense::click());
                        #[cfg(any(target_os = "windows", target_os = "macos"))]
                        crate::app::window_chrome::exclude(ui.ctx(), rect);
                        crate::ui::LoadingSpinner::new()
                            .color(palette().accent)
                            .paint_at(ui, rect.shrink(7.0));
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::ProgressIndicator,
                                ui.is_enabled(),
                                self.language.text("PDF 文字", "PDF text"),
                            )
                        });
                        response
                    } else {
                        icon_button(ui, Icon::BookOpen)
                    }
                },
            )
            .inner;
        let prepare = if ocr_pending {
            prepare.disabled_action_tip(self.pdf_ocr.progress.as_str())
        } else if native_pending {
            prepare.action_tip(format!(
                "{}\n{}",
                self.pdf_ocr.native_progress,
                self.language.text("点击取消", "Click to cancel"),
            ).as_str())
        } else {
            prepare.action_tip(self.language.text("生成 PDF 文字", "Generate PDF text"))
        };
        if prepare.clicked() {
            self.start_pdf_native(super::PdfNativeAction::Auto);
        }
        prepare.context_menu(|ui| {
            ui.add_enabled_ui(!pending && !self.pdf_ocr.original_task.is_pending(), |ui| {
                if ui
                    .button(self.language.text("重新生成文字", "Regenerate text"))
                    .clicked()
                {
                    self.start_pdf_native(super::PdfNativeAction::AutoRegenerate);
                    ui.close();
                }
                // Preserve explicit access to existing independent derived sources.
                if ui
                    .button(
                        self.language
                            .text("使用 PDF 自带文字", "Use embedded PDF text"),
                    )
                    .clicked()
                {
                    self.start_pdf_native(super::PdfNativeAction::Open);
                    ui.close();
                }
                if ui
                    .button(
                        self.language
                            .text("重新提取 PDF 自带文字", "Extract embedded PDF text again"),
                    )
                    .clicked()
                {
                    self.start_pdf_native(super::PdfNativeAction::Regenerate);
                    ui.close();
                }
                if ui
                    .button(
                        self.language
                            .text("使用已有 OCR 识别结果", "Use existing OCR results"),
                    )
                    .clicked()
                {
                    self.start_pdf_native(super::PdfNativeAction::Ocr);
                    ui.close();
                }
            });
        });
        let switch = chrome::pdf_text_switch(
            ui,
            self.language,
            chrome::PdfToolbarState {
                available: self.pdf_ocr.available,
                mode: self.pdf_ocr.mode,
            },
            true,
            self.pdf_ocr.original_task.is_pending(),
        );
        if switch.clicked() && self.toggle_pdf_ocr_view() {
            ui.ctx().request_repaint();
        }
    }

    fn toolbar_content_left(&mut self, toolbar_width: f32) -> f32 {
        let default = reading_content_left(toolbar_width, &self.reader.style());
        if !self.pdf_zoom_enabled() {
            return default;
        }
        self.reader
            .current_spread()
            .ok()
            .and_then(|spread| {
                page_image_left(&spread.primary).map(|left| left + spread.primary_offset_x)
            })
            .filter(|left| (0.0..toolbar_width).contains(left))
            .unwrap_or(default)
    }

    pub(super) fn current_chapter_title(&self) -> &str {
        let Some(active_id) = self.snapshot.active_toc_id.as_deref() else {
            return &self.display_metadata.title;
        };
        if self.translation.enabled
            && let Some(label) = self.translation.toc_labels.get(active_id)
        {
            return label;
        }
        self.reader
            .toc_items()
            .iter()
            .find(|item| item.id == active_id)
            .map_or(&self.display_metadata.title, |item| item.label.as_str())
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let right_pad = egui::Margin {
            right: chrome::SIDEBAR_CONTENT_RIGHT_PADDING,
            ..egui::Margin::ZERO
        };
        egui::Frame::NONE.inner_margin(right_pad).show(ui, |ui| {
            match chrome::sidebar_toolbar(
                ui,
                self.language,
                self.reading_mode,
                self.ui.sidebar_pinned,
                self.ui.sidebar_tab,
                &self.shortcuts.search,
                !self.ui.opening_toolbar_pending,
                self.ui.sidebar_motion.value,
            ) {
                Some(chrome::SidebarAction::TogglePin) => {
                    self.ui.sidebar_pinned = !self.ui.sidebar_pinned
                }
                Some(chrome::SidebarAction::Tab(SidebarTab::Search)) => self.open_search(),
                Some(chrome::SidebarAction::Tab(tab)) => self.set_sidebar_tab(tab),
                None => {}
            }
            self.book_summary(ui);
            ui.separator();
        });
        ui.add_space(4.0);
        match self.ui.sidebar_tab {
            SidebarTab::Toc => {
                egui::Frame::NONE.inner_margin(right_pad).show(ui, |ui| self.toc(ui));
            }
            SidebarTab::Highlights => self.highlights(ui),
            SidebarTab::Search => {
                egui::Frame::NONE.inner_margin(right_pad).show(ui, |ui| self.search(ui));
            }
        }
    }

    fn floating_sidebar(&mut self, ctx: &egui::Context, progress: f32) {
        // A floating navigation drawer spans the whole window, including the caption row.
        // The backdrop also covers the caption row; window controls receive the same dimming.
        let screen = ctx.content_rect();
        let scrim_left =
            (screen.left() + self.ui.sidebar_display_width * progress).min(screen.right());
        // Keep both the tint and its click target outside the drawer even when
        // egui raises the backdrop's area after a pointer interaction.
        let scrim_rect = Rect::from_min_max(Pos2::new(scrim_left, screen.top()), screen.max);
        if scrim_rect.width() <= 0.0 {
            return self.floating_sidebar_panel(ctx, screen, progress);
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        crate::app::window_chrome::dim_header(
            ctx,
            0.31 * progress,
            scrim_left,
        );
        let scrim = egui::Area::new(egui::Id::unique("reader-sidebar-scrim"))
            .fade_in(false)
            .order(egui::Order::Foreground)
            .sense(egui::Sense::click())
            .fixed_pos(scrim_rect.min)
            .constrain(false)
            .default_size(scrim_rect.size())
            .show(ctx, |ui| {
                ui.set_clip_rect(scrim_rect);
                ui.allocate_space(scrim_rect.size());
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                let paint_rect = Rect::from_min_max(
                    Pos2::new(scrim_rect.left(), screen.top() + TOOLBAR_HEIGHT),
                    screen.max,
                );
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                let paint_rect = scrim_rect;
                ui.painter().with_clip_rect(paint_rect).rect_filled(
                    scrim_rect,
                    0.0,
                    Color32::BLACK.gamma_multiply(0.31 * progress),
                );
            });
        if scrim.response.clicked() {
            self.set_sidebar_open(false);
        }
        self.floating_sidebar_panel(ctx, screen, progress);
    }

    fn floating_sidebar_panel(&mut self, ctx: &egui::Context, screen: Rect, progress: f32) {
        egui::Area::new(egui::Id::unique("reader-sidebar-floating"))
            .fade_in(false)
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(
                screen.left() - self.ui.sidebar_display_width * (1.0 - progress),
                screen.top(),
            ))
            .constrain(false)
            .default_size(Vec2::new(self.ui.sidebar_display_width, screen.height()))
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let frame = chrome::sidebar_frame(true);
                let inset = frame.total_margin().sum();
                frame.show(ui, |ui| {
                    ui.set_width((self.ui.sidebar_display_width - inset.x).max(1.0));
                    ui.set_height((screen.height() - inset.y).max(1.0));
                    self.sidebar(ui);
                });
            });
    }

    fn focus_assistant_overlay(&mut self, ctx: &egui::Context, page_rect: Rect) {
        self.sync_focus_chat_session();
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let viewport = ctx.content_rect();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let viewport = crate::app::window_chrome::body_rect(ctx);
        let content_right = self.focus_content_right(page_rect);
        self.focus_data_indicator_overlays(ctx, page_rect, viewport, content_right);
        if !self.focus_assistant_popup_visible() {
            return;
        }

        let anchor_y = self
            .focused_unit_screen_center_y(page_rect)
            .unwrap_or_else(|| page_rect.center().y);
        let (x, width) = focus_side_overlay_bounds(content_right, viewport.right(), 420.0);
        let width = width.max(120.0);
        let has_conversation = self.current_chat_has_data() || self.chat.error.is_some();
        let (content_height, frame_margin) = if has_conversation {
            (
                (viewport.height() * 0.58)
                    .clamp(280.0, 520.0)
                    .max(self.chat.popup_footer_height + 96.0)
                    .min((viewport.height() - 50.0).max(96.0)),
                egui::Margin {
                    left: 12,
                    right: 12,
                    top: 12,
                    bottom: 6,
                },
            )
        } else {
            (
                self.chat.popup_footer_height.max(ASSISTANT_INPUT_HEIGHT),
                egui::Margin::symmetric(10, 6),
            )
        };
        let frame = focus_assistant_frame(frame_margin);
        let frame_insets = frame.total_margin().sum();
        let height = content_height + frame_insets.y;
        let y = (anchor_y - height / 2.0).clamp(
            viewport.top() + 16.0,
            (viewport.bottom() - height - 16.0).max(viewport.top() + 16.0),
        );
        let dialog = egui::Area::new(egui::Id::unique("focus-assistant"))
            .order(egui::Order::Middle)
            .fixed_pos(Pos2::new(x, y))
            .show(ctx, |ui| {
                frame.show(ui, |ui| {
                    ui.set_width(width - frame_insets.x);
                    // The previous footer height positions the popup. Let the frame
                    // shrink to the current contents when the footer gets smaller.
                    ui.set_max_height(content_height);
                    self.focus_assistant_dialog(ui, has_conversation);
                });
            });
        let clicked_outside = ctx.input(|input| {
            input.pointer.any_click()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|position| !dialog.response.rect.contains(position))
        });
        if clicked_outside {
            self.close_assistant_panel();
            ctx.memory_mut(egui::Memory::stop_text_input);
        }
    }

    fn pointer_over_footnote_popup(&self, ctx: &egui::Context) -> bool {
        let pointer = ctx.pointer_hover_pos();
        self.ui.focus_footnotes_visible
            && ctx.data(|data| {
                data.get_temp::<Rect>(egui::Id::unique("reader-footnote-popup-rect"))
                    .is_none_or(|rect| pointer.is_some_and(|point| rect.contains(point)))
            })
    }

    fn footnote_scroll_key(&self) -> egui::Id {
        if self.is_focus_mode()
            && let Some(unit) = self.focus_units.get(self.focus_unit_index)
        {
            // Source identity survives translation, sentence splitting and reflow.
            return egui::Id::unique((
                "focus-footnotes",
                &self.book_id,
                &unit
                    .list_group
                    .as_ref()
                    .map_or(&unit.range, |g| &g.range)
                    .start
                    .spine,
                &unit
                    .list_group
                    .as_ref()
                    .map_or(&unit.range, |g| &g.range)
                    .start
                    .node,
            ));
        }
        egui::Id::unique((
            "classic-footnotes",
            &self.book_id,
            self.classic_footnotes
                .iter()
                .map(|note| {
                    (
                        note.stable_id,
                        note.number,
                        note.owner
                            .as_ref()
                            .map(rebook_publication::source_block_identity),
                        note.stable_id.is_none().then(|| note.popup_text()),
                    )
                })
                .collect::<Vec<_>>(),
        ))
    }

    fn popup_footnotes(&self) -> &[super::FocusFootnote] {
        if self.is_focus_mode() {
            self.focus_units
                .get(self.focus_unit_index)
                .map_or(&[], |unit| unit.popup_footnotes())
        } else {
            &self.classic_footnotes
        }
    }

    fn show_anchor_preview(&mut self, ctx: &egui::Context, page_rect: Rect) {
        let Some(preview) = self.anchor_preview.clone() else {
            return;
        };
        let mut close = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        let palette = palette();
        let max_width = (page_rect.width() - 48.0).clamp(320.0, 560.0);
        let max_height = (page_rect.height() - 80.0).clamp(220.0, 520.0);
        let area = egui::Area::new(egui::Id::new("reader-anchor-preview"))
            .order(egui::Order::Middle)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(palette.surface)
                    .stroke(egui::Stroke::new(1.0, palette.border))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_min_width(max_width.min(360.0));
                        ui.set_max_width(max_width);
                        ui.horizontal(|ui| {
                            if !preview.title.is_empty() {
                                ui.label(
                                    egui::RichText::new(&preview.title)
                                        .strong()
                                        .size(16.0)
                                        .color(palette.text),
                                );
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_button(ui, Icon::X)
                                    .action_tip(self.language.text("关闭", "Close"))
                                    .clicked()
                                {
                                    close = true;
                                }
                            });
                        });
                        if !preview.title.is_empty() && !preview.paragraphs.is_empty() {
                            ui.add_space(8.0);
                        }
                        egui::ScrollArea::vertical()
                            .max_height(max_height - 56.0)
                            .show(ui, |ui| {
                                for (idx, paragraph) in preview.paragraphs.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(8.0);
                                    }
                                    ui.label(
                                        egui::RichText::new(paragraph)
                                            .size(14.5)
                                            .color(palette.text),
                                    );
                                }
                            });
                    });
            });
        if !close
            && ctx.input(|input| {
                input.pointer.any_pressed()
                    && input
                        .pointer
                        .interact_pos()
                        .is_some_and(|pos| !area.response.rect.contains(pos))
            })
        {
            close = true;
        }
        if close {
            self.anchor_preview = None;
            ctx.request_repaint();
        }
    }

    fn active_popup_footnote_text(&self, ctx: &egui::Context) -> Option<&str> {
        let notes = self.popup_footnotes();
        let scroll_key = self.footnote_scroll_key();
        let pending = self.citation_popup_target.as_ref().and_then(|target| {
            notes
                .iter()
                .find(|note| note.reference().as_ref() == Some(target))
        });
        let active = if self.is_focus_mode()
            && self
                .ui
                .focus_footnote_scroll_positions
                .contains_key(&scroll_key)
        {
            ctx.data_mut(|data| {
                data.get_temp::<super::footnote_navigation::Navigation>(
                    scroll_key.with("block-navigation"),
                )
            })
            .and_then(|navigation| navigation.active)
            .and_then(|key| {
                notes
                    .iter()
                    .find(|note| footnote_row_key(scroll_key, note) == key)
            })
        } else {
            None
        };
        pending
            .or(active)
            .or_else(|| notes.first())
            .map(|note| {
                self.footnote_loader
                    .text(
                        note,
                        self.language
                            .text("未能读取脚注内容", "Footnote content is unavailable"),
                    )
                    .trim()
            })
            .filter(|text| !text.is_empty())
    }

    fn toggle_focused_formula_notes(&mut self, ctx: &egui::Context) -> bool {
        if !self.is_focus_mode() || !self.focus_units_ready { return false; }
        let Some(unit) = self.focus_units.get(self.focus_unit_index) else { return false; };
        let ranges = std::iter::once(unit.range.clone()).chain(unit.paint_ranges.iter().cloned()).collect::<Vec<_>>();
        if !self.semantic_source.toggle_formula_notes(&ranges) { return false; }
        self.semantic_layout.presentation_anchor = Some(unit.range.clone());
        self.ui.focus_actions_visible = false;
        self.refresh_semantic_layout();
        ctx.request_repaint();
        true
    }

    pub(super) fn focus_footnote_overlay(&mut self, ctx: &egui::Context, page_rect: Rect) {
        if self.media_preview_is_open() || !self.ui.focus_footnotes_visible {
            return;
        }
        let mut footnotes = self.popup_footnotes().to_vec();
        let unavailable = self
            .language
            .text("未能读取脚注内容", "Footnote content is unavailable");
        for note in &mut footnotes {
            note.text = self.footnote_loader.text(note, unavailable).to_owned();
        }
        if footnotes.is_empty() {
            self.close_focus_footnotes();
            return;
        }

        let scroll_key = self.footnote_scroll_key();
        let scroll_offset = self
            .ui
            .focus_footnote_scroll_positions
            .get(&scroll_key)
            .copied()
            .unwrap_or(0.0);
        let mut next_scroll_offset = scroll_offset;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let viewport = ctx.content_rect();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let viewport = crate::app::window_chrome::body_rect(ctx);
        let style = self.reader.style();
        let content_right = page_rect.left()
            + reading_content_left(page_rect.width(), &style)
            + reading_content_width(page_rect.width(), &style);
        let Some((x, minimum_width, width_cap)) = (if self.is_focus_mode()
            && self.assistant_is_docked()
            && self.ui.assistant_panel.is_some()
        {
            footnote_popup_sidebar_bounds(content_right, viewport)
        } else {
            footnote_popup_side_bounds(content_right, viewport.right())
        }) else {
            // Keep the popup state, but never cover the reader when the window
            // has no room for even the frame. Resizing can reveal it again.
            return;
        };
        let maximum_body_height = (viewport.height() * 0.52).clamp(160.0, 380.0);
        let frame_horizontal_margin = 24.0;
        let scrollbar_reserve = 8.0;
        let style = ctx.style_of(crate::ui::theme());
        let text_width = (width_cap - frame_horizontal_margin - scrollbar_reserve).max(1.0);
        let body_font = egui::TextStyle::Body.resolve(style.as_ref());
        let text_color = palette().text;
        let marker_slot = footnotes
            .iter()
            .map(|note| {
                let marker = if note.citation.is_some() {
                    format!("[{}]", note.number)
                } else {
                    note.number.to_string()
                };
                self.footnote_layout
                    .marker_width(
                        self.source.as_ref(),
                        &marker,
                        &self.reader.style(),
                        body_font.size,
                    )
                    .unwrap_or(body_font.size * 1.5)
            })
            .fold(0.0_f32, f32::max);
        let mut layout_notes = |text_width| {
            footnotes
                .iter()
                .map(|note| {
                    let marker = if note.citation.is_some() {
                        format!("[{}]", note.number)
                    } else {
                        note.number.to_string()
                    };
                    self.footnote_layout.set_media_context(self.source.as_ref(), note.owner.as_ref().or_else(|| note.citation.as_ref().map(|(source, _)| source)));
                    self.footnote_layout
                        .layout_aligned_marked(
                            self.source.as_ref(),
                            note.popup_text(),
                            &marker,
                            &self.reader.style(),
                            body_font.size,
                            text_color,
                            crate::ui::footnote_link_color(),
                            text_width,
                            marker_slot,
                        )
                        .unwrap_or_else(|error| {
                            if text_width >= 84.0 {
                                tracing::warn!(%error, "footnote layout failed");
                            }
                            super::footnote_layout::FootnoteLayout::fallback_marked(
                                ctx,
                                note.popup_text(),
                                &marker,
                                &body_font,
                                text_color,
                                crate::ui::footnote_link_color(),
                                text_width,
                                marker_slot,
                            )
                        })
                })
                .collect::<Vec<_>>()
        };
        let widest_layouts = layout_notes(text_width);
        let width = footnote_popup_width(&widest_layouts, minimum_width, width_cap);
        let footnote_text_layouts = if (width - width_cap).abs() < 0.5 {
            widest_layouts
        } else {
            layout_notes((width - frame_horizontal_margin - scrollbar_reserve).max(1.0))
        };
        let scroll_target = self.citation_popup_target.take();
        let measured_text_height = footnote_text_layouts
            .iter()
            .map(|layout| layout.height)
            .sum::<f32>();
        // Each additional item has one separator plus the vertical spacing on
        // both sides. The small safety inset covers fractional glyph metrics.
        let item_spacing = 9.0;
        // Match the default separator spacing used below.
        let separator_spacing = 6.0;
        let separator_height =
            footnotes.len().saturating_sub(1) as f32 * (item_spacing * 2.0 + separator_spacing);
        let measured_body_height = (measured_text_height + separator_height + 2.0)
            .clamp(body_font.size.max(19.0), maximum_body_height);
        let height_id = scroll_key.with("measured-height");
        let panel_height = ctx
            .data_mut(|data| data.get_temp::<f32>(height_id))
            .unwrap_or(measured_body_height + 24.0);
        let anchor_y = if self.is_focus_mode() {
            self.focused_footnote_screen_center_y(page_rect)
                .unwrap_or_else(|| page_rect.center().y)
        } else {
            self.classic_footnote_anchor_y
                .unwrap_or_else(|| page_rect.center().y)
        };
        let y = (anchor_y - panel_height / 2.0).clamp(
            viewport.top() + 16.0,
            (viewport.bottom() - panel_height - 16.0).max(viewport.top() + 16.0),
        );
        let keyboard_scroll = std::mem::take(&mut self.ui.focus_footnote_scroll_delta);
        let focus_popup = self.is_focus_mode();
        let row_keys: Vec<_> = footnotes
            .iter()
            .map(|note| footnote_row_key(scroll_key, note))
            .collect();
        let navigation_key = scroll_key.with("block-navigation");
        let mut block_navigation = focus_popup.then(|| {
            let mut navigation = if self
                .ui
                .focus_footnote_scroll_positions
                .contains_key(&scroll_key)
            {
                ctx.data_mut(|data| {
                    data.get_temp::<super::footnote_navigation::Navigation>(navigation_key)
                })
                .unwrap_or_default()
            } else {
                super::footnote_navigation::Navigation::default()
            };
            if navigation.active.is_none() {
                navigation.offset = scroll_offset;
            }
            let mut top = 0.0;
            let rows = footnote_text_layouts
                .iter()
                .zip(&row_keys)
                .map(|(layout, key)| {
                    let row = super::footnote_navigation::Row {
                        key: *key,
                        top,
                        height: layout.height,
                    };
                    top += layout.height + item_spacing * 2.0 + separator_spacing;
                    row
                })
                .collect();
            navigation.synchronize(
                rows,
                measured_body_height,
                measured_text_height + separator_height,
            );
            if let Some(target) = &scroll_target {
                if let Some(index) = footnotes
                    .iter()
                    .position(|note| note.reference().as_ref() == Some(target))
                {
                    navigation.select(row_keys[index]);
                }
            }
            navigation
        });
        let mut marker_return = None;
        let mut media_click = None;
        let return_to_marker_text = self.language.text("??????", "Return to reference");

        let overlay = egui::Area::new(egui::Id::unique("focus-footnotes"))
            .order(egui::Order::Middle)
            .fixed_pos(Pos2::new(x, y))
            // Area's viewport constraint may otherwise shift a cached, wider
            // popup back over the text during width changes.
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(Rect::from_min_max(
                    Pos2::new(x, viewport.top()),
                    viewport.right_bottom(),
                ));
                focus_assistant_frame(egui::Margin::same(12)).show(ui, |ui| {
                    ui.set_width((width - 24.0).max(1.0));
                    let wheel_scroll = ui.input_mut(|input| {
                        // Block navigation already animates its own motion. Egui's
                        // smoothed tail must not become a second navigation action.
                        let over_popup = input.pointer.hover_pos().is_some_and(|position| {
                            Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, panel_height)).contains(position)
                        });
                        if self.assistant_is_docked() && self.ui.assistant_panel.is_some() && !over_popup {
                            return 0.0;
                        }
                        let delta = if focus_popup {
                            footnote_wheel_delta(input)
                        } else {
                            input.smooth_scroll_delta.y
                        };
                        input.smooth_scroll_delta.y = 0.0;
                        delta
                    });
                    let routed_scroll = if let Some(navigation) = &mut block_navigation {
                        navigation.wheel(wheel_scroll, WHEEL_PAGE_THRESHOLD, WHEEL_TURN_COOLDOWN);
                        if keyboard_scroll != 0.0 {
                            navigation.navigate(if keyboard_scroll < 0.0 {
                                PageDirection::Previous
                            } else {
                                PageDirection::Next
                            });
                        }
                        if navigation.advance(Instant::now()) {
                            ctx.request_repaint();
                        }
                        0.0
                    } else {
                        wheel_scroll - keyboard_scroll
                    };
                    let scroll_offset = block_navigation
                        .as_ref()
                        .map_or(scroll_offset, |navigation| navigation.offset);
                    ui.horizontal_top(|ui| {
                        let content_width = ui.available_width().max(1.0);
                        ui.vertical(|ui| {
                            ui.set_width(content_width);
                            let scroll = footnote_scroll_area(maximum_body_height)
                                .id_salt(scroll_key)
                                .vertical_scroll_offset(scroll_offset)
                                .show(ui, |ui| {
                                    if routed_scroll.abs() > f32::EPSILON {
                                        ui.scroll_with_delta(Vec2::new(0.0, routed_scroll));
                                    }
                                    ui.set_width((ui.available_width() - 8.0).max(1.0));
                                    ui.spacing_mut().item_spacing.y = item_spacing;
                                    for (index, layout) in footnote_text_layouts.iter().enumerate()
                                    {
                                        if index > 0 {
                                            ui.add(
                                                egui::Separator::default()
                                                    .spacing(separator_spacing),
                                            );
                                        }
                                        let active = block_navigation.as_ref().is_some_and(|navigation| {
                                            navigation.active == Some(row_keys[index])
                                        });
                                        let active_layout = active.then(|| {
                                            let note = &footnotes[index];
                                            let marker = if note.citation.is_some() {
                                                format!("[{}]", note.number)
                                            } else {
                                                note.number.to_string()
                                            };
                                            let marker_color = super::render::active_footnote_marker_color();
                                            self.footnote_layout.set_media_context(self.source.as_ref(), note.owner.as_ref().or_else(|| note.citation.as_ref().map(|(source, _)| source)));
                                            self.footnote_layout.layout_aligned_marked(
                                                self.source.as_ref(), note.popup_text(), &marker,
                                                &self.reader.style(), body_font.size, text_color,
                                                marker_color, layout.width, marker_slot,
                                            ).unwrap_or_else(|_| {
                                                super::footnote_layout::FootnoteLayout::fallback_marked(
                                                    ctx, note.popup_text(), &marker, &body_font,
                                                    text_color, marker_color, layout.width, marker_slot,
                                                )
                                            })
                                        });
                                        let row = ui.push_id(row_keys[index], |ui| {
                                            if focus_popup && !active {
                                                ui.multiply_opacity(0.45);
                                            }
                                            if let Some(key) = active_layout.as_ref().unwrap_or(layout).paint(ui) {
                                                let note = &footnotes[index];
                                                if let Some(origin) = note.owner.clone().or_else(|| note.citation.as_ref().map(|(s, _)| s.clone())) {
                                                    media_click = Some((origin, key));
                                                }
                                            }
                                        }).response;
                                        if focus_popup {
                                            let marker_rect = Rect::from_min_size(
                                                row.rect.min,
                                                Vec2::new(
                                                    marker_slot + body_font.size * 0.3,
                                                    body_font.size * 1.5,
                                                ),
                                            );
                                            let response = ui
                                                .interact(
                                                    marker_rect,
                                                    row_keys[index].with("return-to-marker"),
                                                    egui::Sense::click(),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .action_tip(return_to_marker_text);
                                            if response.clicked() {
                                                marker_return = footnotes[index].reference();
                                                if let Some(navigation) = &mut block_navigation {
                                                    navigation.select(row_keys[index]);
                                                }
                                            }
                                        }
                                        if !focus_popup
                                            && scroll_target.is_some()
                                            && footnotes[index].citation == scroll_target
                                        {
                                            row.scroll_to_me(Some(egui::Align::Center));
                                        }
                                    }
                                });
                            next_scroll_offset = scroll.state.unclamped_offset().y;
                            if let Some(navigation) = &mut block_navigation {
                                if ctx.input(|input| input.pointer.any_down()) {
                                    navigation.accept_manual_scroll(next_scroll_offset);
                                } else {
                                    navigation.offset = next_scroll_offset;
                                }
                            }
                        });
                    });
                });
            });
        ctx.data_mut(|data| {
            data.insert_temp(
                egui::Id::unique("reader-footnote-popup-rect"),
                overlay.response.rect,
            )
        });
        if let Some(navigation) = block_navigation {
            let active = footnotes
                .get(navigation.index())
                .and_then(super::FocusFootnote::reference);
            if active != self.active_footnote_reference {
                self.set_active_footnote_reference(active);
                ctx.request_repaint();
            }
            ctx.data_mut(|data| data.insert_temp(navigation_key, navigation));
        }
        if let Some(reference) = marker_return {
            self.scroll_to_footnote_reference(&reference);
            ctx.request_repaint();
        }
        self.ui
            .focus_footnote_scroll_positions
            .insert(scroll_key, next_scroll_offset);
        if let Some((origin, key)) = media_click { self.open_media_preview(ctx, origin, key); }
        let actual_height = overlay.response.rect.height();
        ctx.data_mut(|data| data.insert_temp(height_id, actual_height));
        if (actual_height - panel_height).abs() > 0.5 {
            ctx.request_discard("footnote popup height changed");
        }
        if self.is_focus_mode() {
            self.classic_footnote_overlay_rect = None;
        } else {
            self.classic_footnote_overlay_rect = Some(overlay.response.rect);
        }
        let outside_body_click = ctx.input(|input| {
            input
                .pointer
                .primary_clicked()
                .then(|| input.pointer.interact_pos())
                .flatten()
                .filter(|position| {
                    page_rect.contains(*position) && !overlay.response.rect.contains(*position)
                })
        });
        if let Some(position) = outside_body_click {
            let x = position.x - page_rect.left() - self.preview_offset_x(page_rect.width());
            let y = position.y - page_rect.top();
            // Clicking another reference switches the popup; only ordinary
            // body clicks dismiss it. Keep popup scrolling/selection untouched.
            if self.citation_at_canvas(x, y).is_none()
                && self
                    .footnote_source_at_canvas(x, y)
                    .ok()
                    .flatten()
                    .is_none()
            {
                self.close_focus_footnotes();
                ctx.request_repaint();
            }
        }
    }

    fn focus_data_indicator_overlays(
        &mut self,
        ctx: &egui::Context,
        page_rect: Rect,
        viewport: Rect,
        content_right: f32,
    ) {
        let mut clicked_chat_index = None;
        let mut clicked_note_index = None;
        for index in 0..self.focus_units.len() {
            let current_replacement_visible = index == self.focus_unit_index
                && (self.ui.focus_actions_visible
                    || self.ui.focus_footnotes_visible
                    || self.focus_assistant_popup_visible()
                    || self.thought_popup.is_some());
            if current_replacement_visible {
                continue;
            }
            let Some(anchor_y) = self.focus_unit_screen_center_y_at(index, page_rect) else {
                continue;
            };
            if anchor_y + 33.0 < viewport.top() || anchor_y - 33.0 > viewport.bottom() {
                continue;
            }
            let has_chat = self.focus_chat_has_data_at(index);
            let has_thoughts = self.focus_has_thoughts_at(index);
            let group_height = if has_chat && has_thoughts {
                66.0
            } else {
                30.0
            };
            if anchor_y + group_height / 2.0 < viewport.top()
                || anchor_y - group_height / 2.0 > viewport.bottom()
            {
                continue;
            }
            let x = (content_right + 12.0).min(viewport.right() - 44.0);
            let mut y = anchor_y - group_height / 2.0;
            if has_chat {
                let hover_text = self.language.text("打开段落对话", "Open paragraph chat");
                let clicked = egui::Area::new(egui::Id::unique(("focus-chat-indicator", index)))
                    .order(egui::Order::Middle)
                    .fixed_pos(Pos2::new(x, y))
                    .show(ctx, |ui| {
                        focus_data_indicator(ui, Icon::SelectionAi, hover_text)
                    })
                    .inner;
                if clicked {
                    clicked_chat_index = Some(index);
                }
                y += 36.0;
            }
            if has_thoughts {
                let hover_text = self.language.text("查看段落想法", "Open paragraph note");
                let clicked = egui::Area::new(egui::Id::unique(("focus-note-indicator", index)))
                    .order(egui::Order::Middle)
                    .fixed_pos(Pos2::new(x, y))
                    .show(ctx, |ui| {
                        focus_data_indicator(ui, Icon::SelectionNote, hover_text)
                    })
                    .inner;
                if clicked {
                    clicked_note_index = Some(index);
                }
            }
        }
        if let Some(index) = clicked_chat_index {
            self.ui.focus_actions_visible = false;
            self.annotation_note_draft = None;
            self.close_thought_popup();
            self.select_focus_unit(index);
            self.open_focus_assistant();
        } else if let Some(index) = clicked_note_index {
            self.close_assistant_panel();
            self.select_focus_unit(index);
            self.open_focus_thoughts_or_editor();
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the compact focus toolbar keeps its actions and editor transitions together"
    )]
    fn focus_actions_overlay(&mut self, ctx: &egui::Context, page_rect: Rect) {
        let pending = self.focus_units.get(self.focus_unit_index)
            .is_some_and(|unit| self.passage_chart_pending(&unit.range));
        if !self.ui.focus_actions_visible && !pending {
            return;
        }
        let viewport = crate::ui::overlay_rect(ctx);
        let anchor_y = self
            .focused_unit_screen_center_y(page_rect)
            .unwrap_or_else(|| page_rect.center().y);
        let content_right = self.focus_content_right(page_rect);
        let note_open = self.annotation_note_draft.is_some();
        let (x, width) = if note_open {
            let (x, width) =
                focus_side_overlay_bounds(content_right, viewport.right(), FOCUS_NOTE_MAX_WIDTH);
            (x, width.max(FOCUS_NOTE_MIN_WIDTH))
        } else {
            ((content_right + FOCUS_OVERLAY_GAP).min(viewport.right() - 52.0), 40.0)
        };
        let chart_control = self.current_focus_chart_control();
        let mut y = focus_actions_overlay_y(note_open, anchor_y, viewport);
        if !note_open && (chart_control.is_some() || pending) {
            y = y.min((viewport.bottom() - 190.0).max(viewport.top() + 12.0));
        }
        let mut chat = false;
        let mut highlight = false;
        let mut open_note = false;
        let mut structure = false;
        let mut switch_chart = false;
        let mut save_note = false;
        let mut cancel_note = false;
        let can_annotate = self.focus_has_annotatable_units();
        let can_structure = self.focus_has_structurable_units();
        let chat_hover = crate::ui::ActionTip::shortcut(
            self.language.text("聊天", "Chat"),
            &self.shortcuts.focus_chat,
        );
        let marked = self.focus_has_highlight();
        let highlight_hover = crate::ui::ActionTip::shortcut(
            self.language.text(
                if marked { "删除高亮" } else { "高亮" },
                if marked { "Remove highlight" } else { "Highlight" },
            ),
            &self.shortcuts.focus_highlight,
        );
        let note_hover = crate::ui::ActionTip::shortcut(
            self.language.text("写想法", "Write a note"),
            &self.shortcuts.focus_note,
        );
        let structure_active = self.focus_structure_is_active();
        let structure_hover = crate::ui::ActionTip::shortcut(
            self.language.text(
                if structure_active { "恢复原段落" } else { "按句分段" },
                if structure_active { "Restore paragraph" } else { "Split by sentence" },
            ),
            &self.shortcuts.focus_structure,
        );
        let area = egui::Area::new(egui::Id::unique("focus-actions"))
            .order(egui::Order::Middle)
            .fixed_pos(Pos2::new(x, y))
            .show(ctx, |ui| {
                if pending && !self.ui.focus_actions_visible {
                    ui.add(crate::ui::LoadingSpinner::new().color(palette().accent));
                } else if let Some(draft) = self.annotation_note_draft.as_mut() {
                    focus_assistant_frame(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                        ui.set_width((width - 20.0).max(100.0));
                        match focus_annotation_editor(ui, draft, self.language) {
                            AnnotationEditorAction::None => {}
                            AnnotationEditorAction::Save => save_note = true,
                            AnnotationEditorAction::Cancel => cancel_note = true,
                        }
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        // Keep the four numbered actions above Chat (Tab), even while charting.
                        ui.add_enabled_ui(can_annotate, |ui| {
                            highlight = focus_toolbar_circle_button(
                                ui,
                                if marked {
                                    Icon::SelectionRemoveHighlight
                                } else {
                                    Icon::SelectionHighlight
                                },
                                marked,
                            )
                            .action_tip(highlight_hover)
                            .clicked();
                            open_note = focus_toolbar_circle_button(ui, Icon::SelectionNote, false)
                                .action_tip(note_hover)
                                .clicked();
                        });
                        structure = ui
                            .add_enabled_ui(can_structure, |ui| {
                                focus_toolbar_circle_button(ui, Icon::ListTree, structure_active)
                            })
                            .inner
                            .action_tip(structure_hover)
                            .clicked();
                        if pending {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                            let painter = ui.painter();
                            let radius = rect.width() * 0.5;
                            painter.add(egui::epaint::Shadow {
                                offset: [0, 2],
                                blur: 8,
                                spread: 0,
                                color: Color32::from_black_alpha(32),
                            }.as_shape(rect, egui::CornerRadius::same(radius.round() as u8)));
                            painter.circle(
                                rect.center(),
                                radius,
                                palette().surface,
                                egui::Stroke::new(1.0, palette().border),
                            );
                            ui.put(
                                rect.shrink(8.0),
                                crate::ui::LoadingSpinner::new().color(palette().accent),
                            );
                        } else {
                            let chart_active = chart_control.as_ref().is_some_and(|(_, active)| *active);
                            let can_visualize = chart_control.is_some() || can_annotate;
                            let visualize_hover = crate::ui::ActionTip::shortcut(
                                self.language.text(
                                    if chart_active { "恢复原文" } else { "可视化" },
                                    if chart_active { "Restore original" } else { "Visualize" },
                                ),
                                &self.shortcuts.focus_table_chart,
                            );
                            switch_chart = ui
                                .add_enabled_ui(can_visualize, |ui| {
                                    focus_toolbar_circle_button(
                                        ui,
                                        Icon::WandSparkles,
                                        chart_active,
                                    )
                                })
                                .inner
                                .action_tip(visualize_hover)
                                .clicked();
                        }
                        chat = focus_toolbar_circle_button(ui, Icon::SelectionAi, false)
                            .action_tip(chat_hover)
                            .clicked();
                    });
                }
            });
        if chat {
            self.ui.focus_actions_visible = false;
            self.ui.assistant_presentation = super::AssistantPresentation::Popup;
            self.attach_current_focus_reference();
            self.open_focus_assistant();
        } else if highlight {
            self.ui.focus_actions_visible = false;
            self.toggle_focus_highlight();
        } else if open_note {
            self.open_focus_thoughts_or_editor();
        } else if structure {
            self.ui.focus_actions_visible = false;
            self.toggle_current_focus_structure();
        } else if switch_chart {
            self.visualize_current_block(ctx);
        } else if save_note {
            if let Some(draft) = &self.annotation_note_draft {
                self.create_focus_highlight(draft.note.clone());
            }
        } else if cancel_note {
            self.annotation_note_draft = None;
        }
        let clicked_outside = ctx.input(|input| {
            input.pointer.any_click()
                && input
                    .pointer
                    .interact_pos()
                    .is_some_and(|position| !area.response.rect.contains(position))
        });
        if clicked_outside {
            self.ui.focus_actions_visible = false;
            self.annotation_note_draft = None;
            ctx.memory_mut(egui::Memory::stop_text_input);
        }
    }

    fn focus_assistant_dialog(&mut self, ui: &mut egui::Ui, has_conversation: bool) {
        let busy = self.chat.task.is_pending();
        if has_conversation {
            let reserve = self
                .chat
                .popup_footer_height
                .max(assistant_input_row_height(ui))
                + ui.spacing().item_spacing.y;
            let conversation_height = (ui.available_height() - reserve).max(0.0);
            self.assistant_conversation(ui, conversation_height, busy);
        }
        let footer_top = ui.cursor().min.y;
        self.assistant_error(ui);
        self.assistant_annotation_confirmation(ui);
        self.assistant_composer_with_options(ui, false, false, true);
        let measured = (ui.min_rect().bottom() - footer_top).max(0.0);
        if (measured - self.chat.popup_footer_height).abs() > 0.5 {
            self.chat.popup_footer_height = measured;
            ui.ctx().request_discard("chat popup footer changed");
        }
    }

    fn focused_unit_screen_center_y(&self, page_rect: Rect) -> Option<f32> {
        self.focus_unit_screen_center_y_at(self.focus_unit_index, page_rect)
    }

    fn scroll_to_footnote_reference(&mut self, reference: &(rebook_publication::SourceRange, u32)) {
        let Some(viewport) = self.scroll_viewport else {
            return;
        };
        let Some(layout) = &self.scroll_section else {
            return;
        };
        let target = layout.pages.iter().enumerate().find_map(|(index, page)| {
            page.page
                .footnote_reference_bounds(&reference.0, reference.1)
                .first()
                .map(|bounds| {
                    layout.page_tops[index] + (bounds[1] + bounds[3]) * 0.5
                        - layout.page_origins[index]
                })
        });
        if let Some(target) = target {
            let padding = self.scroll_content_padding(viewport.size.y);
            let maximum = (layout.content_height + padding * 2.0 - viewport.size.y).max(0.0);
            self.animate_focus_scroll_to(
                (target + padding - viewport.size.y * 0.5).clamp(0.0, maximum),
            );
        }
    }

    fn focused_footnote_screen_center_y(&self, page_rect: Rect) -> Option<f32> {
        let viewport = self.scroll_viewport?;
        let unit = self.focus_units.get(self.focus_unit_index)?;
        let layout = self.scroll_section.as_ref()?;
        // Navigation includes leading headings; notes belong to the highlighted
        // body only. Resolve against the current layout after translation or
        // sentence splitting, rather than reusing the navigation rectangle.
        let (bounds, _) = super::focus_unit_geometry(layout, &unit.paint_ranges)?;
        Some(focus_unit_screen_center_y(
            bounds,
            viewport.offset_y,
            self.scroll_content_padding(viewport.size.y),
            page_rect,
        ))
    }

    fn focus_unit_screen_center_y_at(&self, index: usize, page_rect: Rect) -> Option<f32> {
        let viewport = self.scroll_viewport?;
        let unit = self.focus_units.get(index)?;
        Some(focus_unit_screen_center_y(
            unit.rect,
            viewport.offset_y,
            self.scroll_content_padding(viewport.size.y),
            page_rect,
        ))
    }

    fn book_summary(&mut self, ui: &mut egui::Ui) {
        chrome::sidebar_book_summary(
            ui,
            &self.display_metadata.title,
            &self.display_metadata.authors,
            self.format.label(),
            self.cover_texture.as_ref(),
        );
    }

    fn visible_toc_row_indices(&self) -> Vec<usize> {
        self.reader
            .toc_items()
            .iter()
            .enumerate()
            .filter(|row| {
                row.1
                    .ancestors
                    .iter()
                    .all(|ancestor| self.ui.expanded_toc.contains(ancestor))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn paint_visible_toc_rows(
        &mut self,
        ui: &mut egui::Ui,
        visible_rows: std::ops::Range<usize>,
        row_indices: &[usize],
        active: Option<&String>,
        keyboard_row: Option<usize>,
    ) -> Option<usize> {
        let mut navigated_row = None;
        let content_width = (ui.available_width() - 12.0).max(1.0);
        ui.set_width(content_width);
        for visible_index in visible_rows {
            let row = self.reader.toc_items()[row_indices[visible_index]].clone();
            let selected = active == Some(&row.id);
            let keyboard_focused = keyboard_row == Some(visible_index);
            let display_label = if self.translation.enabled {
                self.translation
                    .toc_labels
                    .get(&row.id)
                    .unwrap_or(&row.label)
            } else {
                &row.label
            };
            let action = chrome::toc_row(
                ui,
                chrome::TocRowAppearance {
                    id: &row.id,
                    label: display_label,
                    depth: row.depth,
                    has_children: row.has_children,
                    expanded: self.ui.expanded_toc.contains(&row.id),
                    selected,
                    keyboard_focused,
                },
                self.language,
            );
            let toggle = matches!(action, Some(chrome::TocRowAction::Toggle));
            let navigate = matches!(action, Some(chrome::TocRowAction::Navigate));

            if toggle {
                self.toggle_toc(&row.id);
            }
            if navigate && let Some(target) = row.target {
                self.go_to_toc(&row.id, &target);
                navigated_row = Some(visible_index);
            }
        }
        navigated_row
    }

    fn toc(&mut self, ui: &mut egui::Ui) {
        self.pdf_toc_controls(ui);
        let row_indices = self.visible_toc_row_indices();
        let active = self.snapshot.active_toc_id.clone();
        let should_auto_scroll = active != self.ui.last_auto_scrolled_toc;
        let active_row = active.as_ref().and_then(|active| {
            row_indices.iter().position(|&index| {
                self.reader.toc_items().get(index).map(|row| &row.id) == Some(active)
            })
        });
        let keyboard_row = self
            .ui
            .toc_keyboard_row
            .filter(|&row| row < row_indices.len());
        self.ui.toc_keyboard_row = keyboard_row;
        let should_auto_scroll_keyboard =
            keyboard_row != self.ui.last_auto_scrolled_toc_keyboard_row;
        ui.spacing_mut().item_spacing.y = 2.0;
        let item_spacing = ui.spacing().item_spacing.y;
        let row_stride = chrome::toc_row_height() + item_spacing;
        let content_height = toc_content_height(row_indices.len(), item_spacing);
        let scroll_area = egui::ScrollArea::vertical()
            .id_salt(TOC_SCROLL_ID_SALT)
            .auto_shrink([false, false]);
        let keyboard_scroll_delta = if self.is_focus_mode() && self.ui.sidebar_open {
            ui.input(|input| {
                if input.key_pressed(egui::Key::PageUp) {
                    ui.available_height() * 0.8
                } else if input.key_pressed(egui::Key::PageDown) {
                    -ui.available_height() * 0.8
                } else {
                    0.0
                }
            })
        } else {
            0.0
        };
        let mut preserve_bottom_after_navigation = false;
        scroll_area.show_viewport(ui, |ui, viewport| {
            ui.set_height(content_height);

            if keyboard_scroll_delta.abs() > f32::EPSILON {
                ui.scroll_with_delta(Vec2::new(0.0, keyboard_scroll_delta));
            }

            let auto_scroll_row = if should_auto_scroll_keyboard {
                keyboard_row
            } else if should_auto_scroll {
                active_row
            } else {
                None
            };
            if let Some(auto_scroll_row) = auto_scroll_row {
                let row_top = ui.max_rect().top() + toc_row_top(auto_scroll_row, item_spacing);
                let row_rect = Rect::from_min_size(
                    Pos2::new(ui.max_rect().left(), row_top),
                    Vec2::new(ui.max_rect().width(), chrome::toc_row_height()),
                );
                ui.scroll_to_rect(row_rect, Some(egui::Align::Center));
            }

            let visible_rows = stable_virtual_row_range(viewport, row_stride, row_indices.len());
            let y_min = ui.max_rect().top() + toc_row_top(visible_rows.start, item_spacing);
            let y_max = ui.max_rect().top() + toc_row_top(visible_rows.end, item_spacing);
            let visible_rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), y_min..=y_max);
            ui.scope_builder(egui::UiBuilder::new().max_rect(visible_rect), |ui| {
                ui.skip_ahead_auto_ids(visible_rows.start);
                let navigated_row = self.paint_visible_toc_rows(
                    ui,
                    visible_rows,
                    &row_indices,
                    active.as_ref(),
                    keyboard_row,
                );
                preserve_bottom_after_navigation = navigated_row.is_some_and(|row_index| {
                    toc_navigation_keeps_bottom_offset(
                        viewport,
                        content_height,
                        row_index,
                        item_spacing,
                    )
                });
            });
        });
        self.ui.last_auto_scrolled_toc_keyboard_row = self.ui.toc_keyboard_row;
        update_toc_scroll_marker(
            &mut self.ui.last_auto_scrolled_toc,
            preserve_bottom_after_navigation,
            self.snapshot.active_toc_id.as_deref(),
            active,
            should_auto_scroll,
            active_row.is_some(),
        );
    }

    fn pdf_toc_controls(&mut self, ui: &mut egui::Ui) {
        if self.format != rebook_formats::BookFormat::Pdf
            || self.source.table_of_contents_origin()
                == rebook_publication::TableOfContentsOrigin::Embedded
            || !self.plugin_settings.ocr_enabled
        {
            return;
        }
        let pending = self.pdf_toc.task.is_pending();
        let generated = self.source.table_of_contents_origin()
            == rebook_publication::TableOfContentsOrigin::Generated;
        let recognize_label = if generated {
            self.language.text("重新识别目录", "Regenerate contents")
        } else {
            self.language
                .text("AI 识别目录", "Generate contents with AI")
        };
        ui.horizontal(|ui| {
            let recognize = ui.add_enabled_ui(!pending, |ui| small_icon_button(ui, Icon::ScanText));
            let recognize = if pending {
                recognize
                    .inner
                    .disabled_action_tip(self.pdf_toc.progress.as_str())
            } else {
                recognize.inner.action_tip(recognize_label)
            };
            if recognize.clicked() {
                self.start_pdf_toc_generation();
            }
            if generated
                && small_icon_button(ui, Icon::Pencil)
                    .action_tip(self.language.text("编辑目录", "Edit contents"))
                    .clicked()
            {
                self.edit_generated_toc();
            }
        });
    }

    fn pdf_toc_review(&mut self, ctx: &egui::Context) {
        if !self.pdf_toc.editing {
            return;
        }
        let Some(draft) = self.pdf_toc.draft.as_mut() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        let mut remove = None;
        let modal = crate::ui::modal(ctx, egui::Id::unique("pdf-toc-review-modal"), 0.42)
            .frame(
                egui::Frame::new()
                    .fill(palette().surface)
                    .stroke(egui::Stroke::new(1.0, palette().border))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(ctx, |ui| {
                let width = 600.0_f32.min((crate::ui::overlay_rect(ctx).width() - 32.0).max(320.0));
                ui.set_width(width);
                ui.heading(
                    self.language
                        .text("编辑 AI 目录", "Edit generated contents"),
                );
                let entry_count = match self.language.resolved() {
                    crate::preferences::AppLanguage::SimplifiedChinese => {
                        format!("{} 个条目", draft.entries.len())
                    }
                    crate::preferences::AppLanguage::English => {
                        format!("{} entries", draft.entries.len())
                    }
                    crate::preferences::AppLanguage::System => unreachable!(),
                };
                ui.label(
                    RichText::new(format!(
                        "{} · {} · {}",
                        draft.provider_name, draft.model, entry_count
                    ))
                    .color(palette().muted),
                );
                ui.add_space(10.0);
                remove = pdf_toc_editor_table(
                    ui,
                    draft,
                    self.language,
                    self.source.book().sections.len(),
                    (crate::ui::overlay_rect(ctx).height() - 210.0).clamp(120.0, 520.0),
                );
                ui.add_space(14.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if dialog_action_button(ui, self.language.text("保存", "Save"), true).clicked()
                    {
                        apply = true;
                    }
                    if dialog_action_button(ui, self.language.text("取消", "Cancel"), false)
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
        if let Some(index) = remove {
            draft.entries.remove(index);
        }
        if modal.should_close() {
            cancel = true;
        }
        if apply {
            match self.apply_generated_toc() {
                Ok(()) => {
                    self.reopen_notice = Some(
                        self.language
                            .text("PDF 目录已更新", "PDF contents updated")
                            .into(),
                    );
                    self.reopen_error = None;
                }
                Err(error) => self.show_error(error),
            }
        } else if cancel {
            self.pdf_toc.editing = false;
            self.pdf_toc.draft = None;
        }
    }

    fn close_thought_popup_on_outside_click(&mut self, ctx: &egui::Context) {
        if self.thought_popup.is_none() {
            return;
        }
        if let Some(area) = egui::AreaState::load(ctx, thought_popup_id())
            && ctx.input(|input| {
                input.pointer.any_click()
                    && input
                        .pointer
                        .interact_pos()
                        .is_some_and(|pos| !area.rect().contains(pos))
            })
        {
            if self
                .thought_popup
                .as_ref()
                .is_some_and(|popup| popup.editing.is_some() || popup.adding.is_some())
            {
                ctx.memory_mut(egui::Memory::stop_text_input);
            }
            self.close_thought_popup();
        }
    }

    fn thought_popup_keyboard(&mut self, ctx: &egui::Context, interaction_blocked: bool) -> bool {
        let Some(popup) = self.thought_popup.as_mut() else {
            return false;
        };
        if interaction_blocked || !ctx.input(|input| input.focused) {
            return true;
        }
        if ctx.input_mut(|input| thought_key(input, egui::Key::Escape, false)) {
            if popup.editing.take().is_some() || popup.adding.take().is_some() {
                self.detach_thought_edit();
                ctx.memory_mut(egui::Memory::stop_text_input);
            } else {
                self.close_thought_popup();
            }
            return true;
        }
        if popup.editing.is_some() || popup.adding.is_some() {
            return true;
        }
        if self.is_focus_mode() {
            self.thought_card_shortcuts(ctx);
            return true;
        }
        false
    }

    fn thought_card_shortcuts(&mut self, ctx: &egui::Context) {
        let pending = self.annotation_edits.is_pending();
        let Some(popup) = self.thought_popup.as_mut() else {
            return;
        };
        let total_slots = popup.ids.len() + 1;
        let Some(index) = popup.focus_index.filter(|index| *index < total_slots) else {
            return;
        };
        let (up, down, enter, delete, copy) = ctx.input_mut(|input| {
            let up = thought_key(input, egui::Key::ArrowUp, true);
            let down = thought_key(input, egui::Key::ArrowDown, true);
            let enter = thought_key(input, egui::Key::Enter, false);
            let delete = thought_key(input, egui::Key::Backspace, false)
                | thought_key(input, egui::Key::Delete, false);
            let copy = consume_copy_event(&mut input.events)
                | input.consume_key(egui::Modifiers::COMMAND, egui::Key::C)
                | input.consume_key(egui::Modifiers::CTRL, egui::Key::C);
            (up, down, enter, delete, copy)
        });
        if up || down {
            let next = if up {
                if index == 0 {
                    total_slots - 1
                } else {
                    index - 1
                }
            } else {
                (index + 1) % total_slots
            };
            if next != index {
                popup.activate(next);
            }
            return;
        }
        if popup.add_focused() {
            if enter && !pending {
                popup.start_adding();
            }
            return;
        }
        let id = &popup.ids[index];
        if let Some(note) = self
            .highlights
            .iter()
            .find(|row| row.id == *id)
            .and_then(|row| row.note.as_ref())
        {
            if copy {
                ctx.copy_text(note.clone());
            } else if enter {
                self.start_thought_edit();
            } else if delete {
                let id = id.clone();
                self.remove_highlight(id);
            }
        }
    }

    fn start_thought_edit_by_id(&mut self, id: &str) {
        if self.annotation_edits.is_pending() {
            return;
        }
        let Some(popup) = self.thought_popup.as_mut() else {
            return;
        };
        if let Some(note) = self
            .highlights
            .iter()
            .find(|row| row.id == id)
            .and_then(|row| row.note.as_ref())
        {
            popup.editing = Some((
                id.to_owned(),
                AnnotationDraft {
                    note: note.clone(),
                    focus_pending: true,
                },
            ));
            popup.reveal_active = true;
        }
    }

    fn start_thought_edit(&mut self) {
        let Some(id) = self
            .thought_popup
            .as_ref()
            .and_then(|popup| popup.active_id().map(str::to_owned))
        else {
            return;
        };
        self.start_thought_edit_by_id(&id);
    }

    fn thought_popup_overlay(&mut self, ctx: &egui::Context, page_rect: Rect, right_edge: f32) {
        if self.thought_popup.is_none() {
            return;
        }
        let is_focus = self.is_focus_mode();
        let viewport = crate::ui::overlay_rect(ctx);
        let (pivot, pos, width, max_height) = if is_focus {
            let (x, width) = self.focus_thought_bounds(page_rect, right_edge.min(viewport.right()));
            if width < FOCUS_NOTE_MIN_WIDTH - 0.5 {
                return;
            }
            let anchor_y = self
                .focused_unit_screen_center_y(page_rect)
                .unwrap_or(viewport.center().y);
            let max_height = (viewport.height() * 0.55).min(460.0).max(1.0);
            let y = (anchor_y - 16.0).clamp(
                viewport.top() + 12.0,
                (viewport.bottom() - max_height - 52.0).max(viewport.top() + 12.0),
            );
            (egui::Align2::LEFT_TOP, Pos2::new(x, y), width, max_height)
        } else {
            let max_height = (viewport.height() * 0.55).min(460.0).max(1.0);
            (
                egui::Align2::CENTER_BOTTOM,
                Pos2::new(page_rect.center().x, page_rect.bottom() - 20.0),
                CLASSIC_THOUGHT_WIDTH,
                max_height,
            )
        };

        let popup = self.thought_popup.as_mut().unwrap();
        let pending = self.annotation_edits.is_pending();
        let mut action = None;
        let area = egui::Area::new(thought_popup_id())
            .order(egui::Order::Middle)
            .pivot(pivot)
            .fixed_pos(pos)
            .default_width(width)
            .fade_in(true);
        let area = if is_focus {
            area.constrain_to(Rect::from_min_max(
                Pos2::new(pos.x, viewport.top()),
                Pos2::new(pos.x + width, viewport.bottom()),
            ))
        } else {
            area
        };
        area.show(ctx, |ui| {
            ui.set_width(width);
            if is_focus {
                egui::ScrollArea::vertical()
                    .id_salt("thought-cards")
                    .max_height(max_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for (index, id) in popup.ids.iter().enumerate() {
                            let Some(note) = self
                                .highlights
                                .iter()
                                .find(|row| row.id == *id)
                                .and_then(|row| row.note.as_deref())
                            else {
                                continue;
                            };
                            let active = popup.focus_index == Some(index);
                            let dimmed = popup.focus_index.is_some() && !active;
                            let editing = popup
                                .editing
                                .as_mut()
                                .filter(|(editing_id, _)| editing_id == id)
                                .map(|(_, draft)| draft);
                            let card = ui
                                .push_id(id, |ui| {
                                    if dimmed {
                                        ui.multiply_opacity(0.5);
                                    }
                                    thought_card(
                                        ui,
                                        id,
                                        note,
                                        active,
                                        editing,
                                        popup.adding.is_none() && !pending,
                                        self.language,
                                        &mut action,
                                    )
                                })
                                .inner;
                            if !active
                                && !pending
                                && popup.adding.is_none()
                                && popup.editing.is_none()
                                && ui
                                    .interact(
                                        card,
                                        ui.make_persistent_id(("activate", id)),
                                        egui::Sense::click(),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                            {
                                action = Some(ThoughtCardAction::Activate(index));
                            }
                            if active && popup.reveal_active {
                                ui.scroll_to_rect(card, None);
                            }
                        }
                    });
                popup.reveal_active = false;
                if let Some(draft) = popup.adding.as_mut() {
                    thought_card_frame().show(ui, |ui| {
                        ui.add_enabled_ui(!pending, |ui| {
                            if let AnnotationEditorAction::Save =
                                focus_annotation_editor(ui, draft, self.language)
                            {
                                action = Some(ThoughtCardAction::SaveNew(draft.note.clone()));
                            }
                        });
                    });
                } else if popup.editing.is_none() {
                    let add_focused = popup.add_focused();
                    ui.vertical_centered(|ui| {
                        if popup.focus_index.is_some() && !add_focused {
                            ui.multiply_opacity(0.5);
                        }
                        if ui
                            .add_enabled_ui(!pending, |ui| {
                                focus_data_indicator(
                                    ui,
                                    Icon::Plus,
                                    self.language.text("添加想法", "Add thought"),
                                )
                            })
                            .inner
                        {
                            action = Some(ThoughtCardAction::Add);
                        }
                    });
                }
            } else {
                let frame = classic_thought_container_frame();
                let editing_row = popup.editing.is_some();
                frame.show(ui, |ui| {
                    ui.set_width(width - frame.total_margin().sum().x);
                    egui::ScrollArea::vertical()
                        .id_salt("thought-cards")
                        .max_height(max_height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let mut shown_count = 0usize;
                            for id in &popup.ids {
                                let Some(note) = self
                                    .highlights
                                    .iter()
                                    .find(|row| row.id == *id)
                                    .and_then(|row| row.note.as_deref())
                                else {
                                    continue;
                                };
                                if shown_count > 0 {
                                    classic_thought_divider(ui);
                                }
                                shown_count += 1;
                                let editing = popup
                                    .editing
                                    .as_mut()
                                    .filter(|(editing_id, _)| editing_id == id)
                                    .map(|(_, draft)| draft);
                                let actions_enabled =
                                    !pending && (!editing_row || editing.is_some());
                                ui.push_id(id, |ui| {
                                    classic_thought_row(
                                        ui,
                                        id,
                                        note,
                                        editing,
                                        actions_enabled,
                                        self.language,
                                        &mut action,
                                    );
                                });
                            }
                        });
                });
                popup.reveal_active = false;
            }
        });
        match action {
            Some(ThoughtCardAction::Activate(index)) => popup.activate(index),
            Some(ThoughtCardAction::Edit(id)) => self.start_thought_edit_by_id(&id),
            Some(ThoughtCardAction::Delete(id)) => self.remove_highlight(id),
            Some(ThoughtCardAction::SaveEdit) => {
                if let Some((id, draft)) = &popup.editing {
                    let (id, note) = (id.clone(), draft.note.clone());
                    self.update_highlight_note(&id, &note);
                }
            }
            Some(ThoughtCardAction::Add) => popup.start_adding(),
            Some(ThoughtCardAction::SaveNew(note)) => self.add_popup_thought(note),
            None => {}
        }
    }

    fn highlights(&mut self, ui: &mut egui::Ui) {
        let highlights = self.highlights.clone();
        let p = palette();
        let card_width = (ui.available_width() - f32::from(SIDEBAR_PADDING)).max(1.0);
        let anchors: Vec<_> = highlights
            .iter()
            .filter_map(|h| h.ranges.first().map(|r| r.start.clone()))
            .collect();
        let contexts = self.reader.source_contexts(&anchors);
        let mut ctx_iter = contexts.into_iter();
        let mut ordered: Vec<_> = highlights
            .into_iter()
            .map(|h| {
                let context = if h.ranges.is_empty() {
                    None
                } else {
                    ctx_iter.next().flatten()
                };
                let anchor = h.ranges.first().map(|r| &r.start);
                let section = context.as_ref().map_or(usize::MAX, |c| c.section_index);
                let order = context
                    .as_ref()
                    .and_then(|c| c.node_order)
                    .unwrap_or(usize::MAX);
                let offset = anchor.map_or(0, |a| a.text_offset);
                let toc = context.as_ref().and_then(|c| c.toc.as_ref());
                let chapter_id = toc.map_or_else(
                    || {
                        anchor.map_or_else(
                            || "other".to_owned(),
                            |a| format!("spine:{}", a.spine.as_str()),
                        )
                    },
                    |t| t.id.clone(),
                );
                let chapter_title = toc.map_or_else(
                    || {
                        if section == usize::MAX {
                            self.language.text("未归类笔记", "Other notes").to_owned()
                        } else {
                            if self.language.text("zh", "en") == "zh" {
                                format!("第 {} 节", section + 1)
                            } else {
                                format!("Section {}", section + 1)
                            }
                        }
                    },
                    |t| {
                        self.translation
                            .enabled
                            .then(|| self.translation.toc_labels.get(&t.id))
                            .flatten()
                            .filter(|label| !label.trim().is_empty())
                            .cloned()
                            .unwrap_or_else(|| t.label.clone())
                    },
                );
                ((section, order, offset, h.id.clone()), chapter_id, chapter_title, h)
            })
            .collect();
        ordered.sort_by(|a, b| a.0.cmp(&b.0));

        let mut groups: Vec<(String, String, Vec<crate::highlights::StoredHighlight>)> = Vec::new();
        for (_, chapter_id, chapter_title, h) in ordered {
            if let Some(last) = groups.last_mut()
                && last.0 == chapter_id
            {
                last.2.push(h);
            } else {
                groups.push((chapter_id, chapter_title, vec![h]));
            }
        }

        ui.scope(|ui| {
            let scroll = &mut ui.style_mut().spacing.scroll;
            scroll.floating = true;
            scroll.floating_allocated_width = 0.0;
            scroll.bar_width = 4.0;
            scroll.floating_width = 2.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(card_width);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for (group_idx, (_, chapter_title, chapter_highlights)) in
                        groups.into_iter().enumerate()
                    {
                        if group_idx > 0 {
                            ui.add_space(6.0);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(chapter_title)
                                    .size(crate::ui::scaled_font_size(12.0))
                                    .color(p.text),
                            )
                            .truncate(),
                        );
                        for highlight in chapter_highlights {
                        let selected = self.selected_highlight_id.as_deref() == Some(&highlight.id);
                        let has_note = highlight
                            .note
                            .as_deref()
                            .is_some_and(|n| !n.trim().is_empty());
                        let card_fill = if selected {
                            p.accent_soft.gamma_multiply(0.55)
                        } else {
                            p.surface
                        };
                        let frame_resp = egui::Frame::NONE
                            .fill(card_fill)
                            .stroke(egui::Stroke::new(
                                1.0,
                                if selected {
                                    p.accent.gamma_multiply(0.5)
                                } else {
                                    p.border.gamma_multiply(0.7)
                                },
                            ))
                            .corner_radius(egui::CornerRadius::same(10))
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width((card_width - 24.0).max(1.0));
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                let first_line_h = ui.fonts_mut(|fonts| {
                                    fonts.row_height(&egui::FontId::proportional(
                                        crate::ui::scaled_font_size(12.0),
                                    ))
                                });
                                let (badge_rect, _) = ui.allocate_exact_size(
                                    Vec2::new(20.0, first_line_h.max(20.0)),
                                    egui::Sense::hover(),
                                );
                                let badge_center = egui::pos2(
                                    badge_rect.center().x,
                                    badge_rect.top() + first_line_h * 0.5,
                                );
                                ui.painter().circle_filled(
                                    badge_center,
                                    10.0,
                                    p.surface_muted,
                                );
                                let icon_center = if has_note {
                                    badge_center
                                } else {
                                    egui::pos2(badge_center.x, badge_center.y - 0.8)
                                };
                                paint_icon(
                                    ui,
                                    Rect::from_center_size(
                                        icon_center,
                                        Vec2::splat(13.0),
                                    ),
                                    if has_note {
                                        Icon::SelectionNote
                                    } else {
                                        Icon::SelectionHighlight
                                    },
                                    p.muted,
                                );
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    let text_w = ui.available_width().max(40.0);
                                    if let Some(note) = highlight
                                        .note
                                        .as_deref()
                                        .filter(|n| !n.trim().is_empty())
                                    {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(note)
                                                    .size(crate::ui::scaled_font_size(12.0))
                                                    .color(p.text),
                                            )
                                            .wrap(),
                                        );
                                        let mut quote_job = egui::text::LayoutJob::simple(
                                            highlight.quote.split_whitespace().collect::<Vec<_>>().join(" "),
                                            egui::FontId::proportional(crate::ui::scaled_font_size(11.0)),
                                            p.muted,
                                            (text_w - 10.0).max(30.0),
                                        );
                                        quote_job.wrap.max_rows = 3;
                                        quote_job.wrap.overflow_character = Some('…');
                                        let quote_galley = ui.painter().layout_job(quote_job);
                                        let bar_height = quote_galley.size().y.max(16.0);
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            let (bar_rect, _) = ui.allocate_exact_size(
                                                Vec2::new(2.0, bar_height),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                bar_rect,
                                                1.0,
                                                p.border,
                                            );
                                            ui.label(quote_galley);
                                        });
                                    } else {
                                        let mut quote_job = egui::text::LayoutJob::simple(
                                            highlight.quote.split_whitespace().collect::<Vec<_>>().join(" "),
                                            egui::FontId::proportional(crate::ui::scaled_font_size(12.0)),
                                            p.text,
                                            text_w,
                                        );
                                        quote_job.wrap.max_rows = 3;
                                        quote_job.wrap.overflow_character = Some('…');
                                        ui.label(quote_job);
                                    }
                                });
                            });
                        });
                        let card_resp = ui
                            .interact(
                                frame_resp.response.rect,
                                ui.scope_id().with(("highlight-card", &highlight.id)),
                                egui::Sense::click(),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if card_resp.clicked() {
                            self.go_to_highlight(&highlight.id);
                            if has_note {
                                self.open_sidebar_thoughts(&highlight.id);
                            } else {
                                self.close_thought_popup();
                            }
                        }
                    }
                }
            });
        });
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the search panel keeps mode, query, status, and result interactions together"
    )]
    fn search(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let response = compact_input_frame()
            .show(ui, |ui| {
                ui.set_min_width((width - 16.0).max(1.0));
                ui.horizontal(|ui| {
                    let input_width = ui.available_width().max(48.0);
                    let response = ui.add_sized(
                        [input_width, 32.0],
                        egui::TextEdit::singleline(&mut self.search.query)
                            .hint_text(self.language.text("搜索正文", "Search book"))
                            .frame(egui::Frame::NONE)
                            .align(egui::Align2::LEFT_CENTER)
                            .margin(egui::Margin::symmetric(2, 0)),
                    );
                    response
                })
                .inner
            })
            .inner;
        if std::mem::take(&mut self.search.focus_input) {
            response.request_focus();
        }
        if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            self.start_search();
        }
        if !self.search.status.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(&self.search.status)
                    .size(crate::ui::scaled_font_size(12.0))
                    .color(palette().muted),
            );
        }
        ui.add_space(4.0);
        let clicked = self
            .search
            .cards
            .show(ui, &self.search.results, self.language);
        if let Some(result) = clicked
            .and_then(|index| self.search.results.get(index))
            .cloned()
        {
            self.go_to_search_result(&result);
        }
    }

    fn assistant(&mut self, ui: &mut egui::Ui) {
        ui.allocate_exact_size(
            Vec2::new(ui.available_width(), TOOLBAR_HEIGHT),
            egui::Sense::hover(),
        );
        self.assistant_actions(ui);

        let busy = self.chat.task.is_pending();
        // The rows below the transcript are measured rather than predicted:
        // their height follows the chips' aspect ratios, the reference rows,
        // the error line and the confirmation list, and a prediction that runs
        // short pushes the input row out of the panel. The first frame has no
        // measurement yet and falls back to the composer's reserved height.
        let footer_reserve = if self.chat.footer_height > 0.0 {
            self.chat.footer_height
        } else {
            ASSISTANT_COMPOSER_RESERVED_HEIGHT + ASSISTANT_BOTTOM_PADDING
        };
        let conversation_height = (ui.available_height() - footer_reserve).max(0.0);
        self.assistant_conversation(ui, conversation_height, busy);
        let footer_top = ui.cursor().min.y;
        self.assistant_error(ui);
        self.assistant_annotation_confirmation(ui);
        self.assistant_composer(ui);
        let measured = ui.cursor().min.y - footer_top + ASSISTANT_BOTTOM_PADDING;
        if (measured - self.chat.footer_height).abs() > 0.5 {
            self.chat.footer_height = measured;
            // Reflow before painting, then stop once the footer height settles.
            ui.ctx().request_discard("chat footer changed");
        }
    }

    fn assistant_actions(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let width = ui.available_width();
        ui.allocate_ui_with_layout(
            Vec2::new(width, TOOLBAR_CONTROL_SIZE),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!self.chat.task.is_pending(), |ui| {
                        if icon_button(ui, Icon::SquarePen)
                            .action_tip(self.language.text("发起新对话", "New conversation"))
                            .clicked()
                        {
                            self.start_new_chat();
                        }
                    });
                });
            },
        );
        ui.add_space(6.0);
    }

    fn assistant_conversation(&mut self, ui: &mut egui::Ui, height: f32, busy: bool) {
        let messages = self.chat.messages.clone();
        let streaming_progress = self
            .chat
            .streaming
            .as_ref()
            .map(|s| s.progress.clone())
            .unwrap_or_default();
        let streaming_content = self
            .chat
            .streaming
            .as_ref()
            .map(|streaming| streaming.content.clone());
        let routed_scroll = self.assistant_conversation_scroll_delta(ui);
        let mut clicked_citation = None;
        let mut clicked_attachment = None;
        let mut conversation_scroll = egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false]);
        if self.is_focus_mode() {
            // Wheel events are routed explicitly so a foreground footnote can
            // consume them without also scrolling the sidebar underneath it.
            conversation_scroll =
                conversation_scroll.scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR);
        }
        let scroll_output = conversation_scroll.show(ui, |ui| {
                let content_width =
                    (ui.available_width() - ASSISTANT_SCROLLBAR_GUTTER).max(1.0);
                ui.set_width(content_width);
                if messages.is_empty() && !busy && !self.assistant_is_docked() {
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), height),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            ui.add_space(ASSISTANT_EMPTY_TOP_PADDING);
                            ui.add(icon(Icon::MessageCircle).size(27.0).color(palette().muted));
                            ui.label(
                                RichText::new(
                                    self.language
                                        .text("围绕当前书籍提问", "Ask about this book"),
                                )
                                .strong()
                                .color(palette().text),
                            );
                            ui.label(
                                RichText::new(self.language.text(
                                    "可以总结章节、解释选中的段落，\n或搜索书中的概念。",
                                    "Summarize sections, explain a selection,\nor find concepts in the book.",
                                ))
                                .size(crate::ui::scaled_font_size(12.0))
                                .color(palette().muted),
                            );
                        },
                    );
                }
                for (message_ordinal, message) in messages.iter().enumerate() {
                    if message.thinking_seconds.is_some() || !message.progress.is_empty() {
                        show_chat_progress(ui, (self.chat.session_id, message_ordinal), &message.progress, false, true, message.thinking_seconds.unwrap_or(0), self.language);
                    }
                    if !message.images.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.weak(self.language.text("附带图片", "Attached images"));
                            for (index, image) in message.images.iter().enumerate() {
                                if ui.small_button(format!("{}", index + 1)).clicked() {
                                    clicked_attachment = Some(image.clone());
                                }
                            }
                        });
                    }
                    capture_clicked_citation(
                        &mut clicked_citation,
                        chat_message_card(
                            ui,
                            message.role,
                            message
                                .display_content
                                .as_deref()
                                .unwrap_or(&message.content),
                            self.language,
                            &mut self.chat_markdown,
                            message_ordinal,
                            false,
                        ),
                    );
                    ui.add_space(10.0);
                }
                if busy {
                    let thinking_seconds = self.chat.streaming.as_ref().map_or(0, |s| s.thinking_seconds.unwrap_or_else(|| s.started.elapsed().as_secs()));
                    show_chat_progress(ui, (self.chat.session_id, messages.len()), &streaming_progress, true, streaming_content.as_ref().is_some_and(|s| !s.is_empty()), thinking_seconds, self.language);
                    if let Some(content) = streaming_content
                        .as_deref()
                        .filter(|content| !content.is_empty())
                    {
                    capture_clicked_citation(
                        &mut clicked_citation,
                        chat_message_card(
                            ui,
                            ChatRole::Assistant,
                            content,
                            self.language,
                            &mut self.chat_markdown,
                            messages.len(),
                            true,
                        ),
                    );
                    }
                }
                // egui applies programmatic scroll deltas to the next ScrollArea
                // that finishes. Submit after nested tool/markdown areas finish
                // so the conversation receives its keyboard and focus-wheel input.
                if routed_scroll != 0.0 {
                    ui.scroll_with_delta(Vec2::new(0.0, routed_scroll));
                }
            });
        let clicked_visual_preview = self.chat_markdown.take_clicked_visual_preview();
        if let Some(image) = clicked_attachment {
            match image.preview_image() {
                Ok(image) => self.open_color_image_preview(ui.ctx(), image, "chat-attachment"),
                Err(error) => self.chat.error = Some(error),
            }
        }
        auto_scroll_assistant_selection(ui.ctx(), &scroll_output);
        if let Some(locator) = clicked_citation {
            self.open_chat_citation(&locator);
        }
        if let Some(preview) = clicked_visual_preview {
            self.open_color_image_preview(ui.ctx(), preview.image, "chat-visual-preview");
        }
    }

    fn assistant_conversation_scroll_delta(&mut self, ui: &mut egui::Ui) -> f32 {
        if self.is_focus_mode() && self.ui.assistant_panel.is_some() {
            let keyboard = std::mem::take(&mut self.chat.pending_keyboard_scroll_delta);
            let accepts_wheel = self.focus_assistant_popup_visible()
                || ui.rect_contains_pointer(ui.max_rect())
                    && !self.pointer_over_footnote_popup(ui.ctx());
            let wheel = if accepts_wheel {
                ui.input_mut(|input| {
                    let delta = input.smooth_scroll_delta.y;
                    input.smooth_scroll_delta.y = 0.0;
                    delta
                })
            } else {
                0.0
            };
            return wheel - keyboard;
        }
        -assistant_keyboard_scroll_input(
            ui,
            &self.chat.input,
            self.chat.cursor_char_index,
            &self.chat.references,
        )
        .unwrap_or_default()
    }

    fn assistant_error(&self, ui: &mut egui::Ui) {
        if let Some(error) = &self.chat.error {
            egui::Frame::new()
                .fill(palette().error_fill)
                .stroke(egui::Stroke::new(1.0, palette().error_stroke))
                .corner_radius(8)
                .inner_margin(9)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(error)
                            .size(crate::ui::scaled_font_size(12.0))
                            .color(palette().error_text),
                    );
                });
        }
    }

    fn assistant_annotation_confirmation(&mut self, ui: &mut egui::Ui) {
        let count = self.chat.pending_annotation_actions.len();
        if count == 0 {
            return;
        }
        let mut confirm = false;
        let mut cancel = false;
        egui::Frame::new()
            .fill(palette().surface)
            .stroke(egui::Stroke::new(1.0, palette().border))
            .corner_radius(8)
            .inner_margin(9)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(match self.language.resolved() {
                        crate::preferences::AppLanguage::SimplifiedChinese => {
                            format!("AI 请求执行 {count} 项批注操作")
                        }
                        crate::preferences::AppLanguage::English => {
                            format!("AI requested {count} annotation action(s)")
                        }
                        crate::preferences::AppLanguage::System => unreachable!(),
                    })
                    .size(crate::ui::scaled_font_size(12.0))
                    .color(palette().text),
                );
                for action in self.chat.pending_annotation_actions.iter().take(3) {
                    let detail = match action {
                        crate::plugins::ChatAnnotationAction::Create(annotation) => format!(
                            "{}: {}",
                            self.language.text("新增", "Create"),
                            clipped_annotation_action_text(&annotation.quote)
                        ),
                        crate::plugins::ChatAnnotationAction::Update(annotation) => format!(
                            "{}: {}",
                            self.language.text("修改", "Update"),
                            clipped_annotation_action_text(
                                annotation.note.as_deref().unwrap_or("（清空批注）")
                            )
                        ),
                        crate::plugins::ChatAnnotationAction::Delete { annotation_id } => {
                            format!(
                                "{}: {}",
                                self.language.text("删除", "Delete"),
                                clipped_annotation_action_text(annotation_id)
                            )
                        }
                    };
                    ui.label(
                        RichText::new(detail)
                            .size(crate::ui::scaled_font_size(11.0))
                            .color(palette().muted),
                    );
                }
                let deletes = self.chat.pending_annotation_actions.iter().any(|action| {
                    matches!(action, crate::plugins::ChatAnnotationAction::Delete { .. })
                });
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 32.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        let label = self.language.text("确认", "Confirm");
                        confirm = if deletes {
                            crate::ui::dialog_danger_button(ui, label)
                        } else {
                            dialog_action_button(ui, label, true)
                        }.clicked();
                        cancel = dialog_action_button(ui, self.language.text("取消", "Cancel"), false).clicked();
                    },
                );
            });
        if confirm {
            self.confirm_chat_annotation_actions();
        } else if cancel {
            self.cancel_chat_annotation_actions();
        }
    }

    fn assistant_composer(&mut self, ui: &mut egui::Ui) {
        self.assistant_composer_with_options(ui, true, true, false);
    }

    fn assistant_composer_with_options(
        &mut self,
        ui: &mut egui::Ui,
        show_reference_chips: bool,
        show_container: bool,
        compact: bool,
    ) {
        if !compact {
            ui.add_space(6.0);
        }
        let busy = self.chat.task.is_pending();
        let input_id = ui.make_persistent_id("assistant-chat-input");
        let (initial_references, initial_commands) = self.assistant_suggestions(busy);
        let keys = assistant_composer_keys(
            ui,
            input_id,
            active_suggestion_count(&initial_references, &initial_commands),
        );
        let render =
            self.assistant_composer_input(ui, input_id, show_reference_chips, show_container);
        let (reference_suggestions, command_suggestions) = self.assistant_suggestions(busy);
        let suggestion_count =
            active_suggestion_count(&reference_suggestions, &command_suggestions);
        self.chat.suggestion_index = self
            .chat
            .suggestion_index
            .min(suggestion_count.saturating_sub(1));

        let mut submit = render.submit;
        let suggestion_applied = self.apply_assistant_suggestion_key(
            keys,
            &reference_suggestions,
            &command_suggestions,
            &render.input_response,
            &mut submit,
        );
        if !suggestion_applied && suggestion_count > 0 {
            let (picked_reference, picked_command, hovered_index) = assistant_suggestion_popup(
                ui,
                render.composer_rect,
                &reference_suggestions,
                &command_suggestions,
                self.chat.suggestion_index,
                self.language,
            );
            if let Some(index) = hovered_index {
                self.chat.suggestion_index = index;
            }
            if let Some(reference) = picked_reference {
                self.select_chat_reference(reference);
                render.input_response.request_focus();
            } else if let Some(command) = picked_command {
                self.select_chat_command(command);
                render.input_response.request_focus();
            }
        }
        if submit {
            self.send_chat();
        }
        if !compact {
            ui.add_space(ASSISTANT_BOTTOM_PADDING);
        }
    }

    fn assistant_suggestions(&mut self, busy: bool) -> (Vec<ChatReference>, Vec<ChatCommand>) {
        if self.chat.suggestions_dismissed {
            return (Vec::new(), Vec::new());
        }
        let reference_token_active = chat_reference_token(
            &self.chat.input,
            self.chat.cursor_char_index,
            &self.chat.references,
        )
        .is_some();
        let references = if busy {
            Vec::new()
        } else {
            self.current_chat_reference_suggestions()
        };
        let commands = if busy || reference_token_active {
            Vec::new()
        } else {
            chat_command_suggestions(&self.chat.input)
        };
        (references, commands)
    }

    fn assistant_composer_input(
        &mut self,
        ui: &mut egui::Ui,
        input_id: egui::Id,
        show_reference_chips: bool,
        show_container: bool,
    ) -> AssistantComposerRender {
        // The event loop routes a pasted image by widget id, so the composer
        // has to be on record for every frame it is shown.
        self.chat.composer_id = Some(input_id);
        let references = self.chat.references.clone();
        let mut remove_reference = None;
        let mut pending_image_action = None;
        let mut input_response = None;
        let mut submit = false;
        let move_cursor_to_end = std::mem::take(&mut self.chat.move_cursor_to_end);
        let frame = if show_container {
            compact_input_frame()
        } else {
            egui::Frame::NONE
        };
        let composer = frame.show(ui, |ui| {
            if show_reference_chips {
                remove_reference = chat_reference_chips(ui, &references, self.language);
            }
            pending_image_action =
                chat_pending_image_chips(ui, &mut self.chat.pending_images, self.language);
            if self.chat.paste_task.is_pending() {
                ui.label(self.language.text("正在准备图片…", "Preparing images…"));
            }
            let web_search_ready = self.plugin_settings.web_search.enabled
                && self
                    .plugin_settings
                    .providers
                    .iter()
                    .find(|p| p.id == self.plugin_settings.chat_provider)
                    .is_some_and(|provider| {
                        crate::plugins::web_search::route(
                            &self.plugin_settings.web_search,
                            provider,
                            &self.plugin_settings.chat_model,
                        )
                        .is_ok_and(|route| {
                            !matches!(route, crate::plugins::web_search::SearchRoute::Off)
                        })
                    });
            let button_count = if web_search_ready { 2.0 } else { 1.0 };
            let trailing_width =
                button_count * crate::ui::ICON_BUTTON_SIZE + ASSISTANT_INPUT_ACTION_GAP;
            let row_width = ui.available_width();
            let input_width = (row_width - trailing_width).max(24.0);
            let row_height = assistant_input_row_height(ui);
            ui.allocate_ui_with_layout(
                Vec2::new(row_width, row_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = ASSISTANT_INPUT_ACTION_GAP;
                    let hint_text = self.language.text(
                        "询问这本书，输入 / 使用技能或 @ 引用…",
                        "Ask this book, type / for skills or @ to reference…",
                    );
                    let mut output = centered_assistant_text_edit(
                        ui,
                        &mut self.chat.input,
                        input_id,
                        input_width,
                        row_height,
                        hint_text,
                    );
                    if output.response.changed() {
                        self.chat.suggestion_index = 0;
                        self.chat.suggestions_dismissed = false;
                    }
                    self.chat.cursor_char_index = output.cursor_range.map_or_else(
                        || self.chat.input.chars().count(),
                        |range| range.primary.index.into(),
                    );
                    if move_cursor_to_end {
                        let cursor = CCursor::new(self.chat.input.chars().count());
                        output
                            .state
                            .cursor
                            .set_char_range(Some(CCursorRange::one(cursor)));
                        output.state.store(ui.ctx(), output.response.id);
                        output.response.request_focus();
                        self.chat.cursor_char_index = cursor.index.into();
                    }
                    input_response = Some(output.response.response.clone());
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if web_search_ready {
                        let enabled = self
                            .chat
                            .web_search_enabled
                            .unwrap_or(self.plugin_settings.web_search.enabled);
                        if crate::ui::selectable_icon_button(ui, Icon::Globe, enabled)
                            .action_tip(
                                self.language
                                    .text("\u{8054}\u{7f51}\u{641c}\u{7d22}", "Web search"),
                            )
                            .clicked()
                        {
                            self.chat.web_search_enabled = Some(!enabled);
                        }
                    }
                    submit = icon_button(ui, Icon::Send)
                        .action_tip(self.language.text("发送", "Send"))
                        .clicked();
                },
            );
        });
        if let Some(id) = remove_reference {
            self.remove_chat_reference(&id);
        }
        match pending_image_action {
            Some(PendingImageAction::Remove(index)) => self.remove_chat_pending_image(index),
            Some(PendingImageAction::Preview(image)) => {
                self.open_color_image_preview(ui.ctx(), image, "chat-pending-image");
            }
            None => {}
        }
        AssistantComposerRender {
            composer_rect: composer.response.rect,
            input_response: input_response.expect("chat input is always rendered"),
            submit,
        }
    }

    fn apply_assistant_suggestion_key(
        &mut self,
        keys: AssistantComposerKeys,
        references: &[ChatReference],
        commands: &[ChatCommand],
        input_response: &egui::Response,
        submit: &mut bool,
    ) -> bool {
        let suggestion_count = active_suggestion_count(references, commands);
        if keys.input_had_focus && keys.initial_suggestion_count > 0 && suggestion_count > 0 {
            match keys.movement {
                AssistantSuggestionMovement::Forward => {
                    self.chat.suggestion_index =
                        move_suggestion_index(self.chat.suggestion_index, suggestion_count, true);
                }
                AssistantSuggestionMovement::Backward => {
                    self.chat.suggestion_index =
                        move_suggestion_index(self.chat.suggestion_index, suggestion_count, false);
                }
                AssistantSuggestionMovement::None => {}
            }
        }
        let input_is_active = input_response.has_focus() || input_response.lost_focus();
        let apply = input_is_active
            && keys.initial_suggestion_count > 0
            && suggestion_count > 0
            && keys.acceptance != AssistantSuggestionAcceptance::None;
        if !apply {
            if input_is_active
                && keys.acceptance == AssistantSuggestionAcceptance::Enter
                && suggestion_count == 0
            {
                *submit = true;
            }
            return false;
        }
        if let Some(reference) = references.get(self.chat.suggestion_index).cloned() {
            self.select_chat_reference(reference);
            input_response.request_focus();
            return true;
        }
        let Some(command) = commands.get(self.chat.suggestion_index).copied() else {
            return false;
        };
        let exact_non_argument_command =
            !command.requires_args && self.chat.input.trim().eq_ignore_ascii_case(command.name);
        if keys.acceptance == AssistantSuggestionAcceptance::Enter && exact_non_argument_command {
            *submit = true;
        } else {
            self.select_chat_command(command);
            input_response.request_focus();
        }
        true
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the compact reader menu keeps its mutually exclusive mode actions together"
    )]
    fn menu(&mut self, ctx: &egui::Context) {
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let assistant_inset = if self.is_focus_mode() {
            0.0
        } else {
            ASSISTANT_WIDTH * self.ui.assistant_motion.value.clamp(0.0, 1.0)
        };
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let assistant_inset = crate::app::window_chrome::reserve_width(ctx);
        self.text_settings_popup(ctx, assistant_inset);
        self.selection_mode_popup(ctx);
        if matches!(
            self.ui.overlay,
            ReaderOverlay::TextSettings | ReaderOverlay::SelectionMode
        ) {
            return;
        }
        let progress = self.ui.menu_motion.value.clamp(0.0, 1.0);
        if progress <= 0.001 {
            return;
        }
        let backdrop_rect = ctx.content_rect();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        crate::app::window_chrome::dim_controls(ctx, 0.06 * progress);
        let backdrop = egui::Area::new(egui::Id::unique("reader-menu-backdrop"))
            .fade_in(false)
            .order(egui::Order::Foreground)
            .sense(egui::Sense::click_and_drag())
            .fixed_pos(backdrop_rect.min)
            .constrain(false)
            .default_size(backdrop_rect.size())
            .show(ctx, |ui| {
                ui.allocate_space(backdrop_rect.size());
                ui.painter().rect_filled(
                    backdrop_rect,
                    0.0,
                    egui::Color32::BLACK.gamma_multiply(0.06 * progress),
                );
            });
        egui::Area::new(egui::Id::unique("reader-menu"))
            .order(egui::Order::Tooltip)
            .anchor(
                egui::Align2::RIGHT_TOP,
                Vec2::new(
                    -16.0,
                    TOOLBAR_HEIGHT + 8.0 - (1.0 - progress) * 8.0,
                ),
            )
            .show(ctx, |ui| {
                ui.visuals_mut().interact_cursor = Some(egui::CursorIcon::PointingHand);
                ui.multiply_opacity(progress);
                super::reading_panel::popup_frame(ui.style(), progress)
                    .show(ui, |ui| {
                        ui.set_width(180.0);
                        if navigation_button(
                            ui,
                            Icon::Settings,
                            self.language.text("设置", "Settings"),
                            false,
                        )
                        .clicked()
                        {
                            self.request_settings();
                        }
                        if navigation_button(
                            ui,
                            Icon::Mail,
                            self.language.text("反馈问题", "Report an issue"),
                            false,
                        )
                        .clicked()
                        {
                            self.feedback_requested = true;
                        }
                    });
            });
        let clicked_outside = self.ui.overlay == ReaderOverlay::Menu
            && !self.ui.menu_motion.is_animating()
            && backdrop.response.clicked();
        if clicked_outside {
            self.close_overlay();
        }
    }

    fn selection_mode_popup(&mut self, ctx: &egui::Context) {
        let is_open = !self.is_focus_mode() && self.ui.overlay == ReaderOverlay::SelectionMode;
        let visible = ctx.animate_bool_with_time(
            egui::Id::unique("reader-selection-mode-modal-anim"),
            is_open,
            0.18,
        );
        if visible <= 0.001 {
            return;
        }
        let offset = Vec2::new(-16.0, TOOLBAR_HEIGHT + 8.0 - (1.0 - visible) * 8.0);
        let modal_id = egui::Id::unique("reader-selection-mode-modal");
        let modal_area = crate::ui::modal_area(ctx, modal_id)
            .anchor(egui::Align2::RIGHT_TOP, offset);
        let mut close_requested = false;
        let response = crate::ui::modal(ctx, modal_id, 0.06 * visible)
            .area(modal_area)
            .frame(
                egui::Frame::new()
                    .fill(palette().surface.gamma_multiply(visible))
                    .stroke(egui::Stroke::new(
                        1.0,
                        palette().border.gamma_multiply(visible),
                    ))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 28,
                        spread: 0,
                        color: egui::Color32::from_black_alpha((32.0 * visible) as u8),
                    })
                    .corner_radius(9)
                    .inner_margin(6),
            )
            .show(ctx, |ui| {
                ui.visuals_mut().interact_cursor = Some(egui::CursorIcon::PointingHand);
                ui.multiply_opacity(visible);
                ui.set_width(156.0);
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);

                let choices = [
                    (
                        SelectionGranularity::Free,
                        self.language.text("自由选择", "Free"),
                    ),
                    (
                        SelectionGranularity::Word,
                        self.language.text("按单词选择", "Word"),
                    ),
                    (
                        SelectionGranularity::Sentence,
                        self.language.text("按句子选择", "Sentence"),
                    ),
                    (
                        SelectionGranularity::Paragraph,
                        self.language.text("按段落选择", "Paragraph"),
                    ),
                ];
                for (granularity, label) in choices {
                    let selected = self.selection_granularity == granularity;
                    if navigation_text_button(ui, label, selected).clicked() {
                        self.selection_granularity = granularity;
                        self.request_settings_change(
                            ReaderSettingsChange::SelectionGranularity(granularity),
                        );
                        close_requested = true;
                    }
                }
            });
        if is_open && (close_requested || response.should_close()) {
            self.close_overlay();
        }
    }

    pub(super) fn text_settings_menu(&mut self, ui: &mut egui::Ui) {
        let typography = self.reader.style().typography.clone();
        let is_cjk_book =
            self.source.book().metadata.writing_system() == rebook_publication::WritingSystem::Cjk;

        let picker_id = egui::Id::unique("reader-menu-font-picker-tab");
        let mut active_tab = ui
            .data(|data| data.get_temp::<u8>(picker_id))
            .unwrap_or(0);

        if let Some(next) = capsule_font_size_slider(ui, typography.font_size, self.language) {
            self.request_settings_change(ReaderSettingsChange::FontSize(next));
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(self.language.text("字体", "Font"))
                    .size(crate::ui::scaled_font_size(13.5)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let secondary_label = if is_cjk_book {
                    self.language.text("拉丁字体", "Latin")
                } else {
                    self.language.text("中日韩字体", "CJK")
                };
                let labels = [
                    self.language.text("主要字体", "Primary"),
                    secondary_label,
                    self.language.text("代码字体", "Code"),
                ];
                // add_sized is a minimum for unwrapped buttons. Fit the longest
                // label inside this row so it cannot resize the anchored popup.
                let font_size = 11.5;
                let font = egui::FontId::proportional(crate::ui::scaled_font_size(font_size));
                let label_w = labels
                    .iter()
                    .map(|&text| {
                        ui.painter()
                            .layout_no_wrap(text.into(), font.clone(), palette().text)
                            .size()
                            .x
                    })
                    .fold(0.0_f32, f32::max);
                let margin = egui::Margin::same(2);
                let btn_w = (label_w + 2.0 * ui.spacing().button_padding.x).ceil()
                    .max(if is_cjk_book { 64.0 } else { 68.0 })
                    .min(((ui.available_width() - margin.sum().x) / 3.0).floor().max(1.0));
                let pill_w = btn_w * 3.0;
                egui::Frame::new()
                    .fill(palette().surface_muted)
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(margin)
                    .show(ui, |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(pill_w, 22.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (index, tab_label) in labels.into_iter().enumerate() {
                                    let tab_idx = index as u8;
                                    let selected = active_tab == tab_idx;
                                    if font_picker_tab(
                                        ui,
                                        tab_label,
                                        Vec2::new(btn_w, 22.0),
                                        selected,
                                        font_size,
                                    )
                                    .clicked()
                                    {
                                        active_tab = tab_idx;
                                    }
                                }
                            },
                        );
                    });
            });
        });
        ui.data_mut(|data| data.insert_temp(picker_id, active_tab));
        ui.add_space(6.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 248.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_height(248.0);
                if active_tab == 2 {
                    match grouped_monospace_font_picker(
                        ui,
                        self.language,
                        &typography.monospace_font,
                    ) {
                        Some(FontPickerAction::Select(chosen)) => {
                            let change = ReaderSettingsChange::MonospaceFont(chosen.clone());
                            if crate::fonts::is_family_ready(ui.ctx(), &chosen) {
                                self.request_settings_change(change);
                            } else {
                                crate::fonts::request_family_with_apply(ui.ctx(), &chosen, change);
                            }
                        }
                        Some(FontPickerAction::OpenCustomSearch) => {
                            crate::fonts::request_custom_import(
                                ui.ctx(),
                                crate::fonts::CustomImportTarget::Monospace,
                            );
                        }
                        None => {}
                    }
                } else if is_cjk_book {
                    if active_tab == 0 {
                        match grouped_cjk_font_picker(
                            ui,
                            self.language,
                            &typography.default_cjk_font,
                        ) {
                            Some(FontPickerAction::Select(chosen)) => {
                                let change = ReaderSettingsChange::CjkFont(chosen.clone());
                                if crate::fonts::is_family_ready(ui.ctx(), &chosen) {
                                    self.request_settings_change(change);
                                } else {
                                    crate::fonts::request_family_with_apply(
                                        ui.ctx(),
                                        &chosen,
                                        change,
                                    );
                                }
                            }
                            Some(FontPickerAction::OpenCustomSearch) => {
                                crate::fonts::request_custom_import(
                                    ui.ctx(),
                                    crate::fonts::CustomImportTarget::Cjk,
                                );
                            }
                            None => {}
                        }
                    } else {
                        let inherited_latin = match typography.default_font {
                            rebook_layout::ReaderDefaultFont::Serif => {
                                typography.serif_font.as_str()
                            }
                            rebook_layout::ReaderDefaultFont::SansSerif => {
                                typography.sans_serif_font.as_str()
                            }
                            rebook_layout::ReaderDefaultFont::Other => {
                                typography.other_font.as_str()
                            }
                        };
                        let current = typography
                            .cjk_default_font
                            .as_ref()
                            .map(|c| c.family.as_str())
                            .unwrap_or(inherited_latin);
                        match grouped_latin_font_picker(ui, self.language, current) {
                            Some(FontPickerAction::Select(chosen)) => {
                                let change =
                                    ReaderSettingsChange::CjkLatinFont(Some(chosen.clone()));
                                if crate::fonts::is_family_ready(ui.ctx(), &chosen) {
                                    self.request_settings_change(change);
                                } else {
                                    crate::fonts::request_family_with_apply(
                                        ui.ctx(),
                                        &chosen,
                                        change,
                                    );
                                }
                            }
                            Some(FontPickerAction::OpenCustomSearch) => {
                                crate::fonts::request_custom_import(
                                    ui.ctx(),
                                    crate::fonts::CustomImportTarget::CjkLatin,
                                );
                            }
                            None => {}
                        }
                    }
                } else if active_tab == 0 {
                    let current = match typography.default_font {
                        rebook_layout::ReaderDefaultFont::Serif => typography.serif_font.as_str(),
                        rebook_layout::ReaderDefaultFont::SansSerif => {
                            typography.sans_serif_font.as_str()
                        }
                        rebook_layout::ReaderDefaultFont::Other => typography.other_font.as_str(),
                    };
                    match grouped_latin_font_picker(ui, self.language, current) {
                        Some(FontPickerAction::Select(chosen)) => {
                            let change = ReaderSettingsChange::LatinFont(chosen.clone());
                            if crate::fonts::is_family_ready(ui.ctx(), &chosen) {
                                self.request_settings_change(change);
                            } else {
                                crate::fonts::request_family_with_apply(ui.ctx(), &chosen, change);
                            }
                        }
                        Some(FontPickerAction::OpenCustomSearch) => {
                            crate::fonts::request_custom_import(
                                ui.ctx(),
                                crate::fonts::CustomImportTarget::Latin,
                            );
                        }
                        None => {}
                    }
                } else {
                    let current = typography
                        .latin_cjk_font
                        .as_deref()
                        .unwrap_or(&typography.default_cjk_font);
                    match grouped_cjk_font_picker(ui, self.language, current) {
                        Some(FontPickerAction::Select(chosen)) => {
                            let change = ReaderSettingsChange::LatinCjkFont(Some(chosen.clone()));
                            if crate::fonts::is_family_ready(ui.ctx(), &chosen) {
                                self.request_settings_change(change);
                            } else {
                                crate::fonts::request_family_with_apply(ui.ctx(), &chosen, change);
                            }
                        }
                        Some(FontPickerAction::OpenCustomSearch) => {
                            crate::fonts::request_custom_import(
                                ui.ctx(),
                                crate::fonts::CustomImportTarget::LatinCjk,
                            );
                        }
                        None => {}
                    }
                }
            },
        );
    }

    fn selection_mode_menu(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.label(
            RichText::new(self.language.text("文字选择", "Text selection"))
                .size(crate::ui::scaled_font_size(12.0))
                .color(palette().muted),
        );
        let choices = [
            (
                SelectionGranularity::Free,
                self.language.text("自由", "Free"),
            ),
            (
                SelectionGranularity::Word,
                self.language.text("单词", "Word"),
            ),
            (
                SelectionGranularity::Sentence,
                self.language.text("句子", "Sentence"),
            ),
            (
                SelectionGranularity::Paragraph,
                self.language.text("段落", "Paragraph"),
            ),
        ];
        let requested = choices.into_iter().find_map(|(granularity, label)| {
            navigation_text_button(ui, label, self.selection_granularity == granularity)
                .clicked()
                .then_some(granularity)
        });
        if let Some(granularity) = requested {
            self.selection_granularity = granularity;
            self.request_settings_change(ReaderSettingsChange::SelectionGranularity(granularity));
        }
    }
}

fn capsule_font_size_slider(ui: &mut egui::Ui, value: f32, language: AppLanguage) -> Option<f32> {
    use rebook_app_core::reading::{FONT_SIZES, font_size_index};

    capsule_slider(
        ui,
        font_size_index(value),
        FONT_SIZES.len() - 1,
        language,
        false,
    )
    .map(|index| FONT_SIZES[index])
}

pub(super) fn brightness_slider(ui: &mut egui::Ui, value: u8, language: AppLanguage) -> Option<u8> {
    capsule_slider(
        ui,
        usize::from(value.clamp(30, 100) - 30),
        70,
        language,
        true,
    )
    .map(|i| i as u8 + 30)
}

fn capsule_slider(
    ui: &mut egui::Ui,
    index: usize,
    last: usize,
    language: AppLanguage,
    brightness: bool,
) -> Option<usize> {
    use rebook_app_core::reading::{FONT_SIZES, font_size_index};
    static DEFAULT_FONT_STOP: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
        font_size_index(rebook_layout::ReaderTypography::default().font_size)
    });

    let step = if brightness { 5 } else { 1 };
    let height = 38.0;
    let width = ui.available_width().max(160.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
    // Font stops are evenly spaced on screen. The end icons don't reserve track space.
    let half = height * 0.5;
    let radius = half - 4.0;
    let start = rect.left() + half;
    let usable_w = rect.width() - height;
    let stop_center =
        |i: usize| Pos2::new(start + usable_w * i as f32 / last as f32, rect.center().y);
    let thumb_x = stop_center(index).x;
    let mut left_rect = rect;
    let mut right_rect = rect;
    left_rect.max.x = (rect.left() + height).min(thumb_x - radius);
    right_rect.min.x = (rect.right() - height).max(thumb_x + radius);
    let left_visible = thumb_x - start >= radius + 8.0;
    let right_visible = rect.right() - half - thumb_x >= radius + 10.0;
    let mut track_rect = rect;
    if left_visible {
        track_rect.min.x = left_rect.right();
    }
    if right_visible {
        track_rect.max.x = right_rect.left();
    }

    let size_button = |rect: Rect, id: &str, tip: &str| {
        ui.interact(rect, ui.scope_id().with(id), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .action_tip(tip)
    };
    let left = left_visible.then(|| {
        size_button(
            left_rect,
            "capsule-font-dec",
            if brightness {
                language.text("减小亮度", "Decrease brightness")
            } else {
                language.text("减小字号", "Decrease font size")
            },
        )
    });
    let right = right_visible.then(|| {
        size_button(
            right_rect,
            "capsule-font-inc",
            if brightness {
                language.text("增大亮度", "Increase brightness")
            } else {
                language.text("增大字号", "Increase font size")
            },
        )
    });
    let mut next = index;
    if left.as_ref().is_some_and(egui::Response::clicked) {
        next = index.saturating_sub(step);
    }
    if right.as_ref().is_some_and(egui::Response::clicked) {
        next = (index + step).min(last);
    }

    let track_resp = ui
        .interact(
            track_rect,
            ui.id().with("capsule-font-track"),
            egui::Sense::click_and_drag(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if (track_resp.clicked() || track_resp.dragged())
        && let Some(pos) = track_resp.interact_pointer_pos()
    {
        let ratio = ((pos.x - start) / usable_w).clamp(0.0, 1.0);
        next = (ratio * last as f32).round() as usize;
    }

    let painter = ui.painter();
    let p = palette();
    let (selected, marker, thumb, text) = if p.dark {
        (
            Color32::from_rgb(65, 65, 68),
            Color32::from_rgb(102, 106, 115),
            Color32::from_rgb(165, 165, 168),
            Color32::from_gray(20),
        )
    } else {
        (
            Color32::from_rgb(224, 226, 229),
            Color32::from_rgb(183, 192, 204),
            p.surface,
            p.text,
        )
    };
    let center = stop_center(next);
    let mut filled = rect;
    filled.max.x = center.x + height * 0.5;
    painter.rect_filled(rect, height * 0.5, p.pill_fill);
    painter.rect_filled(filled, height * 0.5, selected);
    for (icon_x, button, icon_size, font_size) in [
        (start, left, 15., 12.),
        (rect.right() - half, right, 20., 17.),
    ] {
        if (center.x - icon_x).abs() < radius + icon_size * 0.5 {
            continue;
        }
        let icon_center = Pos2::new(icon_x, center.y);
        if let Some(response) = button {
            painter.circle_filled(
                icon_center,
                radius,
                crate::ui::action_fill(&response, false),
            );
        }
        let color = p.icon;
        if brightness {
            paint_icon(
                ui,
                Rect::from_center_size(icon_center, Vec2::splat(icon_size)),
                Icon::Sun,
                color,
            );
        } else {
            painter.text(
                icon_center,
                egui::Align2::CENTER_CENTER,
                "A",
                egui::FontId::proportional(crate::ui::scaled_font_size(font_size)),
                color,
            );
        }
    }
    if !brightness && next != *DEFAULT_FONT_STOP {
        painter.circle_filled(stop_center(*DEFAULT_FONT_STOP), 3.0, marker);
    }
    let shadow = egui::Shadow {
        offset: [0, 2],
        blur: 7,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 70 } else { 30 }),
    };
    painter.add(shadow.as_shape(
        Rect::from_center_size(center, Vec2::splat(radius * 2.0)),
        radius as u8,
    ));
    painter.circle_filled(center, radius, thumb);
    painter.text(
        center,
        egui::Align2::CENTER_CENTER,
        if brightness {
            (next + 30).to_string()
        } else {
            (FONT_SIZES[next] as i32).to_string()
        },
        egui::FontId::proportional(crate::ui::scaled_font_size(13.0)),
        text,
    );
    (next != index).then_some(next)
}

#[test]
fn capsule_sliders_fill_to_thumb_and_only_font_has_a_clickable_default_mark() {
    let ctx = egui::Context::default();
    let frame = |brightness, value, events| {
        let mut changed = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(360., 60.))),
                events,
                ..Default::default()
            },
            |ui| {
                changed = if brightness {
                    brightness_slider(ui, value as u8, AppLanguage::English).map(f32::from)
                } else {
                    capsule_font_size_slider(ui, value, AppLanguage::English)
                };
            },
        );
        output.textures_delta.clear();
        let mut marker = None;
        let mut track = Vec::new();
        let mut thumb = None;
        let mut shadow = None;
        for shape in output.shapes {
            match shape.shape {
                egui::Shape::Circle(c) if c.radius == 3. => marker = Some(c.center),
                egui::Shape::Circle(c) if c.radius == 15. => thumb = Some(c.center),
                egui::Shape::Rect(r) if r.blur_width > 0. => shadow = Some(r.rect.center()),
                egui::Shape::Rect(r) if r.rect.height() == 38. => track.push(r),
                _ => {}
            }
        }
        let thumb = thumb.unwrap();
        assert_eq!(track.len(), 2);
        assert_ne!(track[0].fill, track[1].fill);
        assert_eq!(track[0].rect.left(), track[1].rect.left());
        assert!((track[1].rect.right() - track[1].rect.height() / 2. - thumb.x).abs() < 0.1);
        assert!(shadow.unwrap().y > thumb.y);
        if changed.is_none() {
            let half = track[0].rect.height() / 2.;
            if value == if brightness { 100. } else { 40. } {
                assert_eq!(track[1].rect.right(), track[0].rect.right());
            } else if value == if brightness { 30. } else { 16. } {
                assert_eq!(thumb.x, track[0].rect.left() + half);
            }
        }
        (marker, changed)
    };
    for brightness in [30., 75., 100.] {
        assert_eq!(frame(true, brightness, vec![]).0, None);
    }
    frame(false, 16., vec![]);
    let pos = frame(false, 40., vec![]).0.unwrap();
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(false, 40., vec![egui::Event::PointerMoved(pos), button(true)]);
    assert_eq!(frame(false, 40., vec![button(false)]), (None, Some(20.)));
}

#[test]
fn font_size_buttons_follow_every_stop_and_clamp_at_the_ends() {
    use rebook_app_core::reading::FONT_SIZES;

    let ctx = egui::Context::default();
    let mut value = FONT_SIZES[0];
    let mut frame = |events| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 60.0))),
                events,
                ..Default::default()
            },
            |ui| {
                if let Some(next) = capsule_font_size_slider(ui, value, AppLanguage::English) {
                    value = next;
                }
            },
        );
        output.textures_delta.clear();
        value
    };
    frame(Vec::new());
    let mut click = |x| {
        let pos = Pos2::new(x, 19.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(vec![button(false)])
    };
    assert_eq!(click(20.0), 16.0);
    for size in FONT_SIZES.into_iter().skip(1) {
        assert_eq!(click(300.0), size);
    }
    assert_eq!(click(300.0), 40.0);
    for size in FONT_SIZES.into_iter().rev().skip(1) {
        assert_eq!(click(20.0), size);
    }
    assert_eq!(click(160.0), 24.0);
}

fn system_cjk_font_families(language: crate::preferences::AppLanguage) -> &'static [String] {
    static SYSTEM_CJK_ZH: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static SYSTEM_CJK_EN: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let prefer_cjk = language.text("zh", "en") == "zh";
    let slot = if prefer_cjk {
        &SYSTEM_CJK_ZH
    } else {
        &SYSTEM_CJK_EN
    };
    slot.get_or_init(|| {
        let mut engine = rebook_layout::LayoutEngine::new();
        let found = engine.available_reader_font_families_with_locale(prefer_cjk);
        found
            .chinese
            .into_iter()
            .filter(|family| {
                !family.starts_with('.') && crate::fonts::catalog::group_for_family(family).is_none()
            })
            .collect()
    })
}

enum FontPickerAction {
    Select(String),
    OpenCustomSearch,
}

fn font_card_hover_text(
    ctx: &egui::Context,
    language: crate::preferences::AppLanguage,
    family: &str,
    label: &str,
    status: Option<&crate::fonts::Status>,
) -> String {
    if matches!(family, "sans-serif" | "serif" | "monospace") {
        if let Some(resolved) = rebook_layout::resolve_system_generic_family(family) {
            return format!("{label} ({resolved})");
        }
        return label.to_owned();
    }
    if crate::fonts::is_custom_font_id(family) {
        if let Some(file_name) = crate::fonts::family_hover_file_name(ctx, family) {
            return file_name;
        }
        return label.to_owned();
    }
    if matches!(
        status,
        Some(crate::fonts::Status::Pending | crate::fonts::Status::Failed(_))
    ) {
        return language.text("点击后下载", "Click to download").to_owned();
    }
    if let Some(file_name) = crate::fonts::family_hover_file_name(ctx, family) {
        return file_name;
    }
    label.to_owned()
}

fn font_picker_button(
    ui: &mut egui::Ui,
    button: egui::Button<'_>,
    base: Color32,
    radius: u8,
    interactive: bool,
) -> egui::WidgetAtomResponse {
    let button = button.corner_radius(egui::CornerRadius::same(radius));
    if !interactive {
        return button.sense(egui::Sense::hover()).fill(base).atom_ui(ui);
    }
    // Reserve the background behind the button's stroke, text and import icon.
    let background = ui.painter().add(egui::Shape::Noop);
    let painted = button.fill(Color32::TRANSPARENT).atom_ui(ui);
    let response = &painted.response;
    if ui.is_rect_visible(response.rect) {
        let fill = base.blend(crate::ui::action_fill(response, false));
        ui.painter().set(
            background,
            egui::Shape::rect_filled(response.rect, radius, fill),
        );
    }
    painted
}

fn font_picker_tab(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    selected: bool,
    font_size: f32,
) -> egui::Response {
    let p = palette();
    let button = egui::Button::new(
        RichText::new(label)
            .size(crate::ui::scaled_font_size(font_size))
            .color(if selected { p.text } else { p.muted }),
    )
    .truncate()
    .stroke(egui::Stroke::NONE);
    let base = if selected {
        p.surface
    } else {
        Color32::TRANSPARENT
    };
    ui.add_sized(size, |ui: &mut egui::Ui| {
        font_picker_button(ui, button, base, (size.y * 0.5) as u8, true).response
    })
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .action_tip(label)
}

fn font_card_button(
    ui: &mut egui::Ui,
    language: AppLanguage,
    family: &str,
    label: &str,
    width: f32,
    highlighted: bool,
    interactive: bool,
) -> egui::Response {
    let colors = palette();
    let imported = crate::fonts::is_custom_font_id(family);
    let color = if highlighted {colors.text}else{colors.muted};
    let stroke=egui::Stroke::new(1.0,colors.border);
    let text = RichText::new(label)
        .size(crate::ui::scaled_font_size(12.5))
        .color(color);
    let plus_id = egui::IdSalt::new("font-card-import-plus");
    let button = if family == "__custom__" {
        egui::Button::new((egui::Atom::custom(plus_id, Vec2::splat(13.0)), text.clone())).gap(4.0)
    } else {
        egui::Button::new(text.clone())
    }
    .truncate()
    .stroke(stroke);
    let size = Vec2::new(width, crate::ui::scaled_font_size(36.0).max(36.0));
    let response = ui.add_sized(size, |ui: &mut egui::Ui| {
        let painted = font_picker_button(ui, button, if highlighted{colors.hovered_weak_fill}else{colors.surface}, 8, interactive);
        if let Some(rect) = painted.rect(plus_id) {
            paint_icon(ui, rect, Icon::Plus, color);
        }
        painted.response
    });
    if imported {
        let rect = response.rect;
        let painter = ui.painter();
        let inset = if highlighted { 1.25 } else { 0.75 };
        let badge_fg = if highlighted { colors.accent_text } else { colors.muted };
        let badge_bg = if highlighted {
            colors.accent_soft
        } else {
            colors.surface_muted
        };
        let badge = painter.layout_no_wrap(
            language.text("导入", "Custom").to_owned(),
            egui::FontId::proportional(crate::ui::scaled_font_size(8.5)),
            badge_fg,
        );
        let badge_size = badge.size() + Vec2::new(7.0, 2.0);
        let badge_rect = Rect::from_min_size(
            Pos2::new(rect.right() - inset - badge_size.x, rect.top() + inset),
            badge_size,
        );
        let badge_radius = egui::CornerRadius {
            nw: 0,
            ne: 7,
            sw: 5,
            se: 0,
        };
        painter.rect_filled(badge_rect, badge_radius, badge_bg);
        painter.galley(badge_rect.center() - badge.size() * 0.5, badge, badge_fg);
    }
    response
}

#[test]
fn font_picker_hover_and_press_keep_layout_and_respect_download_lock() {
    use egui::{Event, Modifiers, PointerButton, RawInput, Shape};

    for (family, selected, interactive) in [
        (Some("serif"), true, true),
        (Some("monospace"), false, true),
        (Some("__custom__"), false, true),
        (Some("serif"), false, false),
        (None, false, true),
        (None, true, true),
    ] {
        let ctx = egui::Context::default();
        let draw = |events| {
            let mut bounds = Rect::NOTHING;
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let response = match family {
                        Some(id) => font_card_button(
                            ui,
                            AppLanguage::English,
                            id,
                            "Font",
                            120.0,
                            selected,
                            interactive,
                        ),
                        None => font_picker_tab(ui, "Code", Vec2::new(68.0, 22.0), selected, 11.5),
                    };
                    bounds = response.rect;
                },
            );
            output.textures_delta.clear();
            let fill = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::Rect(r) if r.rect == bounds => Some(r.fill),
                    _ => None,
                })
                .unwrap_or(Color32::TRANSPARENT);
            (bounds, fill)
        };
        let (bounds, initial) = draw(vec![]);
        let pos = bounds.center();
        let (hovered, hover) = draw(vec![Event::PointerMoved(pos)]);
        let outside = bounds.right_center() + Vec2::new(20.0, 0.0);
        assert_eq!(draw(vec![Event::PointerMoved(outside)]), (bounds, initial));
        let (pressed, down) = draw(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        assert_eq!(bounds, hovered);
        assert_eq!(bounds, pressed);
        assert_eq!(initial != hover, interactive);
        assert_eq!(hover != down, interactive);
    }
}

fn grouped_cjk_font_picker(
    ui: &mut egui::Ui,
    language: crate::preferences::AppLanguage,
    current_family: &str,
) -> Option<FontPickerAction> {
    let custom_fonts = crate::fonts::custom_cjk_families(ui.ctx());
    let groups: [(&str, &str, usize); 4] = [
        ("system", language.text("内置", "Built-in"), 3 + custom_fonts.len()),
        (
            "canger",
            language.text("仓耳", "Tsanger"),
            crate::fonts::catalog::cjk_families_in_group("canger").len(),
        ),
        (
            "fangzheng",
            language.text("方正", "Founder"),
            crate::fonts::catalog::cjk_families_in_group("fangzheng").len(),
        ),
        (
            "other",
            language.text("其他", "Other"),
            crate::fonts::catalog::cjk_families_in_group("other").len(),
        ),
    ];
    let tab_id = egui::Id::unique("reader-menu-cjk-font-group");
    let default_group = crate::fonts::catalog::group_for_family(current_family).unwrap_or("system");
    let mut active_group = ui
        .data(|data| data.get_temp::<String>(tab_id))
        .unwrap_or_else(|| default_group.to_owned());

    ui.add_space(4.0);
    let bar_width = ui.available_width();
    egui::Frame::new()
        .fill(palette().surface_muted)
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            let inner_w = (bar_width - 6.0).max(120.0);
            let tab_w = inner_w / groups.len() as f32;
            ui.set_width(inner_w);
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal(|ui| {
                for (group_key, group_label, count) in groups {
                    let selected = active_group == group_key;
                    let text = format!("{group_label}({count})");
                    if font_picker_tab(ui, &text, Vec2::new(tab_w, 26.0), selected, 12.0)
                        .clicked()
                    {
                        active_group = group_key.to_owned();
                    }
                }
            });
        });
    ui.data_mut(|data| data.insert_temp(tab_id, active_group.clone()));
    ui.add_space(6.0);

    let items: Vec<(String, String)> = if active_group == "system" {
        let mut list = vec![
            (
                "sans-serif".to_owned(),
                language.text("系统字体", "System font").to_owned(),
            ),
            (
                "LXGW WenKai GB Screen".to_owned(),
                crate::fonts::catalog::display_name("LXGW WenKai GB Screen").to_owned(),
            ),
        ];
        list.extend(custom_fonts);
        list.push((
            "__custom__".to_owned(),
            language.text("导入字体", "Import font").to_owned(),
        ));
        list
    } else {
        crate::fonts::catalog::cjk_families_in_group(&active_group)
            .into_iter()
            .map(|(f, l)| (f.to_owned(), l.to_owned()))
            .collect()
    };
    let mut chosen = None;
    let card_width = ((ui.available_width() - 16.0) / 3.0).max(96.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .min_scrolled_height(196.0)
        .max_height(196.0)
        .show(ui, |ui| {
            egui::Grid::new("reader-menu-cjk-font-grid")
                .num_columns(3)
                .spacing([8.0, 8.0])
                .show(ui, |ui| {
                    let any_downloading = crate::fonts::any_downloading(ui.ctx());
                    for (idx, (family, label)) in items.iter().enumerate() {
                        let is_custom = family == "__custom__";
                        let status = if is_custom {
                            None
                        } else {
                            crate::fonts::family_status(ui.ctx(), family)
                        };
                        let is_downloading = matches!(status, Some(crate::fonts::Status::Downloading(_)));
                        let selected = !is_custom && !any_downloading && family == current_family;
                        let card_text = if is_downloading {
                            language.text("下载中", "Downloading")
                        } else {
                            label.as_str()
                        };
                        let hover_text = font_card_hover_text(
                            ui.ctx(),
                            language,
                            family,
                            label,
                            status.as_ref(),
                        );
                        let mut response = font_card_button(
                            ui,
                            language,
                            family,
                            card_text,
                            card_width,
                            selected || is_downloading,
                            !any_downloading,
                        )
                        .action_tip(hover_text.as_str());
                        if !any_downloading {
                            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                        if let Some(crate::fonts::Status::Downloading(p)) = status {
                            let frac = (p as f32 / 100.0).clamp(0.06, 1.0);
                            let rect = response.rect.shrink(1.0);
                            let clip = egui::Rect::from_min_max(
                                rect.min,
                                egui::pos2(rect.left() + rect.width() * frac, rect.max.y),
                            );
                            ui.painter().with_clip_rect(clip).rect_filled(
                                rect,
                                egui::CornerRadius::same(7),
                                palette().accent.gamma_multiply(0.18),
                            );
                        }
                        if !any_downloading && response.clicked() {
                            chosen = Some(if is_custom {
                                FontPickerAction::OpenCustomSearch
                            } else {
                                FontPickerAction::Select(family.clone())
                            });
                        }
                        if idx % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
        });
    chosen
}

fn system_latin_font_families() -> &'static [String] {
    static SYSTEM_LATIN: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SYSTEM_LATIN.get_or_init(|| {
        let mut engine = rebook_layout::LayoutEngine::new();
        let found = engine.available_reader_font_families_with_locale(false);
        let mut seen = std::collections::HashSet::new();
        let mut list = Vec::new();
        for family in found.latin {
            if crate::fonts::catalog::group_for_family(&family).is_none()
                && seen.insert(family.clone())
            {
                list.push(family);
            }
        }
        list.sort();
        list
    })
}

fn grouped_latin_font_picker(
    ui: &mut egui::Ui,
    language: crate::preferences::AppLanguage,
    current_family: &str,
) -> Option<FontPickerAction> {
    let custom_fonts = crate::fonts::custom_latin_families(ui.ctx());
    let extra_fonts = crate::fonts::catalog::cjk_families_in_group("latin-extra");
    let groups: [(&str, &str, usize); 2] = [
        ("builtin", language.text("内置", "Built-in"), 3 + custom_fonts.len()),
        ("latin-extra", language.text("其他", "Other"), extra_fonts.len()),
    ];
    let tab_id = egui::Id::unique("reader-menu-latin-font-group");
    let default_group = if crate::fonts::catalog::group_for_family(current_family) == Some("latin-extra") {
        "latin-extra"
    } else {
        "builtin"
    };
    let mut active_group = ui
        .data(|data| data.get_temp::<String>(tab_id))
        .unwrap_or_else(|| default_group.to_owned());

    ui.add_space(4.0);
    let bar_width = ui.available_width();
    egui::Frame::new()
        .fill(palette().surface_muted)
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            let inner_w = (bar_width - 6.0).max(120.0);
            let tab_w = inner_w / groups.len() as f32;
            ui.set_width(inner_w);
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal(|ui| {
                for (group_key, group_label, count) in groups {
                    let selected = active_group == group_key;
                    let text = format!("{group_label}({count})");
                    if font_picker_tab(ui, &text, Vec2::new(tab_w, 26.0), selected, 12.0)
                        .clicked()
                    {
                        active_group = group_key.to_owned();
                    }
                }
            });
        });
    ui.data_mut(|data| data.insert_temp(tab_id, active_group.clone()));
    ui.add_space(6.0);

    let items: Vec<(String, String)> = if active_group == "builtin" {
        let mut list = vec![
            (
                "serif".to_owned(),
                language.text("系统字体", "System font").to_owned(),
            ),
            ("Literata".to_owned(), "Literata".to_owned()),
        ];
        list.extend(custom_fonts);
        list.push((
            "__custom__".to_owned(),
            language.text("导入字体", "Import font").to_owned(),
        ));
        list
    } else {
        extra_fonts
            .into_iter()
            .map(|(f, l)| (f.to_owned(), l.to_owned()))
            .collect()
    };

    let mut chosen = None;
    let card_width = ((ui.available_width() - 16.0) / 3.0).max(96.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .min_scrolled_height(196.0)
        .max_height(196.0)
        .show(ui, |ui| {
            egui::Grid::new("reader-menu-latin-font-grid")
                .num_columns(3)
                .spacing([8.0, 8.0])
                .show(ui, |ui| {
                    let any_downloading = crate::fonts::any_downloading(ui.ctx());
                    for (idx, (family, label)) in items.iter().enumerate() {
                        let is_custom = family == "__custom__";
                        let status = if is_custom {
                            None
                        } else {
                            crate::fonts::family_status(ui.ctx(), family)
                        };
                        let is_downloading =
                            matches!(status, Some(crate::fonts::Status::Downloading(_)));
                        let selected = !is_custom && !any_downloading && family == current_family;
                        let card_text = if is_downloading {
                            language.text("下载中", "Downloading")
                        } else {
                            label.as_str()
                        };
                        let hover_text = font_card_hover_text(
                            ui.ctx(),
                            language,
                            family,
                            label,
                            status.as_ref(),
                        );
                        let mut response = font_card_button(
                            ui,
                            language,
                            family,
                            card_text,
                            card_width,
                            selected || is_downloading,
                            !any_downloading,
                        )
                        .action_tip(hover_text.as_str());
                        if !any_downloading {
                            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                        if let Some(crate::fonts::Status::Downloading(p)) = status {
                            let frac = (p as f32 / 100.0).clamp(0.06, 1.0);
                            let rect = response.rect.shrink(1.0);
                            let clip = egui::Rect::from_min_max(
                                rect.min,
                                egui::pos2(rect.left() + rect.width() * frac, rect.max.y),
                            );
                            ui.painter().with_clip_rect(clip).rect_filled(
                                rect,
                                egui::CornerRadius::same(7),
                                palette().accent.gamma_multiply(0.18),
                            );
                        }
                        if !any_downloading && response.clicked() {
                            chosen = Some(if is_custom {
                                FontPickerAction::OpenCustomSearch
                            } else {
                                FontPickerAction::Select(family.clone())
                            });
                        }
                        if idx % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
        });
    chosen
}

fn system_monospace_font_families() -> &'static [String] {
    static SYSTEM_MONO: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SYSTEM_MONO.get_or_init(|| {
        let mut engine = rebook_layout::LayoutEngine::new();
        let found = engine.available_reader_font_families_with_locale(false);
        let default_mono = rebook_layout::default_monospace_font();
        let mut seen = std::collections::HashSet::new();
        let mut list = Vec::new();
        for family in found.monospace {
            if !family.starts_with('.')
                && !family.eq_ignore_ascii_case(default_mono)
                && seen.insert(family.clone())
            {
                list.push(family);
            }
        }
        list.sort();
        list
    })
}

fn grouped_monospace_font_picker(
    ui: &mut egui::Ui,
    language: crate::preferences::AppLanguage,
    current_family: &str,
) -> Option<FontPickerAction> {
    let mut items: Vec<(String, String)> = vec![
        (
            "monospace".to_owned(),
            language.text("系统字体", "System font").to_owned(),
        ),
        ("Maple Mono".to_owned(), "Maple Mono".to_owned()),
        ("Fira Code".to_owned(), "Fira Code".to_owned()),
    ];
    for (family, label) in crate::fonts::custom_latin_families(ui.ctx()) {
        items.push((family, label));
    }
    items.push((
        "__custom__".to_owned(),
        language.text("导入字体", "Import font").to_owned(),
    ));

    let mut chosen = None;
    let card_width = ((ui.available_width() - 16.0) / 3.0).max(96.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .min_scrolled_height(232.0)
        .max_height(232.0)
        .show(ui, |ui| {
            egui::Grid::new("reader-menu-mono-font-grid")
                .num_columns(3)
                .spacing([8.0, 8.0])
                .show(ui, |ui| {
                    let any_downloading = crate::fonts::any_downloading(ui.ctx());
                    for (idx, (family, label)) in items.iter().enumerate() {
                        let is_custom = family == "__custom__";
                        let status = if is_custom {
                            None
                        } else {
                            crate::fonts::family_status(ui.ctx(), family)
                        };
                        let is_downloading =
                            matches!(status, Some(crate::fonts::Status::Downloading(_)));
                        let selected = !is_custom
                            && !any_downloading
                            && family.eq_ignore_ascii_case(current_family);
                        let highlight = selected || is_downloading;
                        let text = if is_downloading {
                            language.text("下载中", "Downloading")
                        } else {
                            label.as_str()
                        };
                        let hover_text = font_card_hover_text(
                            ui.ctx(),
                            language,
                            family,
                            label,
                            status.as_ref(),
                        );
                        let mut response = font_card_button(
                            ui,
                            language,
                            family,
                            text,
                            card_width,
                            highlight,
                            !any_downloading,
                        )
                        .action_tip(hover_text.as_str());
                        if !any_downloading {
                            response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                        if !any_downloading && response.clicked() {
                            chosen = Some(if is_custom {
                                FontPickerAction::OpenCustomSearch
                            } else {
                                FontPickerAction::Select(family.clone())
                            });
                        }
                        if idx % 3 == 2 {
                            ui.end_row();
                        }
                    }
                });
        });
    chosen
}

impl DesktopReader {
    fn selection_action_anchor(
        &mut self,
        rects: &[rebook_reader::ReaderSelectionRect],
    ) -> Option<rebook_reader::ReaderSelectionRect> {
        if self.is_scroll_mode() {
            return rects.last().copied();
        }
        match self.reader.current_spread_positions() {
            Ok(positions) => last_visible_selection_rect(rects, &positions),
            Err(error) => {
                self.error = Some(format!(
                    "Resolve selection toolbar position failed: {error}"
                ));
                rects.last().copied()
            }
        }
    }

    fn selection_actions(&mut self, ctx: &egui::Context, page_rect: Rect) {
        if !self.selection_toolbar_visible {
            return;
        }
        let Some(selection) = &self.selection else {
            return;
        };
        let highlighted = self.selected_highlight_exists();
        let selection_text = selection.text.clone();
        let selection_rects = selection.rects.clone();
        let anchor = self.selection_action_anchor(&selection_rects);
        let position = anchor.map_or(page_rect.center(), |rect| {
            let page_top = if self.is_scroll_mode() {
                self.scroll_section
                    .as_ref()
                    .and_then(|layout| layout.content_y_for_position(rect.position, rect.y))
                    .zip(self.scroll_viewport)
                    .map_or(0.0, |(content_y, viewport)| {
                        content_y - rect.y + self.scroll_content_padding(viewport.size.y)
                            - viewport.offset_y
                    })
            } else {
                0.0
            };
            let point = Vec2::new(rect.x + rect.width * 0.5, page_top + rect.y + rect.height);
            let point = if self.pdf_zoom_enabled() {
                Vec2::from(self.pdf_zoom.transform.to_view(point.into()))
            } else { point };
            page_rect.min + point + Vec2::new(self.preview_offset_x(page_rect.width()), 8.0)
        });
        let mut copy_selection = false;
        let mut create_highlight = false;
        let mut open_note = false;
        let mut save_note = false;
        let mut cancel_note = false;
        let mut quote_selection = false;
        let mut explain = false;
        let note_open = self.annotation_note_draft.is_some();
        if note_open {
            if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                cancel_note = true;
            }
            let width = 360.0_f32.min((page_rect.width() - 16.0).max(1.0));
            let x = page_rect.center().x - width * 0.5;
            egui::Area::new(egui::Id::unique("selection-actions"))
                .order(egui::Order::Tooltip)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(Pos2::new(x, page_rect.bottom() - 20.0))
                .default_width(width)
                .fade_in(true)
                .show(ctx, |ui| {
                    ui.set_width(width);
                    classic_thought_container_frame().show(ui, |ui| {
                        ui.set_width((width - 34.0).max(1.0));
                        if let Some(draft) = self.annotation_note_draft.as_mut() {
                            match classic_thought_editor(ui, draft, self.language) {
                                AnnotationEditorAction::None => {}
                                AnnotationEditorAction::Save => save_note = true,
                                AnnotationEditorAction::Cancel => cancel_note = true,
                            }
                        }
                    });
                });
        } else {
            let style = self.reader.style();
            let content_left =
                page_rect.left() + reading_content_left(page_rect.width(), &style);
            let content_right =
                content_left + reading_content_width(page_rect.width(), &style);
            let constrain_rect = Rect::from_min_max(
                Pos2::new(content_left, page_rect.top() + 8.0),
                Pos2::new(content_right.max(content_left + 1.0), (page_rect.bottom() - 8.0).max(page_rect.top() + 9.0)),
            );
            egui::Area::new(egui::Id::unique("selection-actions"))
                .order(egui::Order::Middle)
                .pivot(egui::Align2::CENTER_TOP)
                .fixed_pos(position)
                .constrain_to(constrain_rect)
                .show(ctx, |ui| {
                    selection_popover_frame(4).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            copy_selection = icon_button(ui, Icon::SelectionCopy)
                                .action_tip(crate::ui::ActionTip::shortcut(self.language.text("复制", "Copy"), &self.shortcuts.copy))
                                .clicked();
                            create_highlight = icon_button(ui, if highlighted {Icon::SelectionRemoveHighlight}else{Icon::SelectionHighlight})
                                .action_tip(if highlighted {self.language.text("删除高亮", "Remove highlight")}else{self.language.text("高亮", "Highlight")})
                                .clicked();
                            open_note = icon_button(ui, Icon::SelectionNote)
                                .action_tip(self.language.text("写想法", "Write a note"))
                                .clicked();
                            quote_selection = icon_button(ui, Icon::AtSign)
                                .action_tip(self.language.text("引用", "Quote"))
                                .clicked();
                            explain = icon_button(ui, Icon::SelectionAi)
                                .action_tip(self.language.text("解释", "Explain"))
                                .clicked();
                        });
                    });
                });
        }
        if copy_selection {
            ctx.copy_text(selection_text);
            self.notice_timer.show(
                &mut self.notice,
                self.language
                    .text("已复制到剪贴板", "Copied to clipboard")
                    .into(),
                Instant::now(),
            );
            ctx.request_repaint_after(super::NOTICE_AUTO_DISMISS_DELAY);
        } else if create_highlight {
            self.toggle_selected_highlight();
        } else if open_note {
            self.annotation_note_draft = Some(AnnotationDraft {
                focus_pending: true,
                ..AnnotationDraft::default()
            });
        } else if save_note {
            let note = self
                .annotation_note_draft
                .as_ref()
                .map(|draft| draft.note.clone());
            self.create_highlight(note);
        } else if cancel_note {
            self.annotation_note_draft = None;
        } else if quote_selection {
            self.quote_selection_to_chat();
        } else if explain {
            self.explain_selection();
        }
    }

    fn classic_footnote_hover_interaction(&mut self, response: &egui::Response) {
        if self.preserve_media_parent_popup() { return; }
        if self.is_focus_mode() {
            return;
        }
        let hover_position = response.ctx.input(|input| input.pointer.hover_pos());
        let over_overlay = hover_position.is_some_and(|position| {
            self.classic_footnote_overlay_rect
                .is_some_and(|rect| rect.expand(12.0).contains(position))
        });
        if let Some(position) = hover_position.filter(|position| response.rect.contains(*position))
        {
            let x = position.x - response.rect.min.x - self.preview_offset_x(response.rect.width());
            let y = position.y - response.rect.min.y;
            match self.classic_footnotes_at_canvas(x, y) {
                Ok(Some(footnotes)) => {
                    let citation = self.citation_at_canvas(x, y);
                    self.show_classic_hover_footnotes(
                        &response.ctx,
                        footnotes,
                        citation,
                        position.y,
                    );
                    return;
                }
                Ok(None) => {}
                Err(error) => self.error = Some(format!("Footnote hover failed: {error}")),
            }
        }
        if !over_overlay {
            let was_visible = self.ui.focus_footnotes_visible;
            self.close_focus_footnotes();
            if was_visible {
                response.ctx.request_repaint();
            }
        }
    }

    fn show_classic_hover_footnotes(
        &mut self,
        ctx: &egui::Context,
        footnotes: Vec<super::FocusFootnote>,
        citation: Option<(rebook_publication::SourceRange, u32)>,
        anchor_y: f32,
    ) {
        if self.ui.focus_footnotes_visible
            && self.classic_footnotes == footnotes
            && self.citation_popup_target == citation
            && self.classic_footnote_anchor_y == Some(anchor_y)
        {
            return;
        }
        self.citation_popup_target = citation;
        self.classic_footnotes = footnotes;
        self.classic_footnote_anchor_y = Some(anchor_y);
        self.ui.focus_footnotes_visible = true;
        self.ui.focus_footnote_scroll_delta = 0.0;
        ctx.request_repaint();
    }

    fn pointer_interaction(&mut self, response: &egui::Response) {
        // The old body is translated while its new line breaks are prepared.
        // Hit testing continues to use the currently installed source geometry.
        let offset_x = self.preview_offset_x(response.rect.width());
        if response.hovered() && response.ctx.input(|input| input.pointer.any_pressed()) {
            self.ui.assistant_keyboard_focus = false;
            if self.assistant_is_docked() {
                response.ctx.memory_mut(egui::Memory::stop_text_input);
            }
        }
        if self.translation.enabled && self.pdf_zoom_enabled() {
            self.translation_tooltip(response, offset_x);
        }
        if let Some(position) = response.hover_pos() {
            let point = self.pdf_document_point(position - response.rect.min - Vec2::new(offset_x, 0.0));
            if let Some((url, bounds)) = self.website_at_canvas(
                point.x,
                point.y,
            ) {
                let bounds = if self.pdf_zoom_enabled() {
                    Rect::from_min_max(
                        Pos2::from(self.pdf_zoom.transform.to_view(bounds.min.to_vec2().into())),
                        Pos2::from(self.pdf_zoom.transform.to_view(bounds.max.to_vec2().into())),
                    )
                } else { bounds };
                response.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                super::footnote_layout::website_tooltip(
                    response,
                    bounds.translate(response.rect.min.to_vec2() + Vec2::new(offset_x, 0.0)),
                    &url,
                );
                if response.clicked() {
                    if let Some(target) = rebook_publication::PublicationUrl::website(&url) {
                        response
                            .ctx
                            .open_url(egui::OpenUrl::new_tab(target.website_url().unwrap()));
                    }
                    return;
                }
            }
        }
        if self.is_focus_mode()
            && let Some(position) = response.hover_pos()
        {
            if self
                .footnote_reference_at_canvas(
                    position.x - response.rect.min.x - offset_x,
                    position.y - response.rect.min.y,
                )
                .is_some()
            {
                response.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        if let Some(p) = response.hover_pos() {
            if self.media_reference_at_canvas(p.x - response.rect.left() - offset_x, p.y - response.rect.top()).is_some() {
                response.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        if let Some(p)=response.hover_pos() {
            let point=self.pdf_document_point(p-response.rect.min-Vec2::new(offset_x,0.));
            if self.internal_link_at_canvas(point.x,point.y).is_some() {response.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);}
        }
        self.classic_footnote_hover_interaction(response);
        let Some(position) = response.interact_pointer_pos() else {
            if !response.ctx.input(|input| input.pointer.primary_down()) {
                self.image_pointer_state = ImagePointerState::Idle;
            }
            return;
        };
        let point = self.pdf_document_point(position - response.rect.min - Vec2::new(offset_x, 0.0));
        let x = point.x;
        let y = point.y;
        self.image_long_press_interaction(response, x, y);
        if !self.is_focus_mode() && response.drag_started() {
            self.begin_text_selection(x, y);
        }
        if !self.is_focus_mode() && response.dragged() {
            self.update_text_selection(x, y);
        }
        if !self.is_focus_mode() && response.drag_stopped() {
            // `drag_delta()` is zero on egui's release frame. A
            // `drag_stopped` response has already crossed the drag threshold,
            // so treating it as moved preserves the completed selection.
            self.finish_text_selection(x, y, true);
        }
        if response.clicked() {
            if matches!(
                self.image_pointer_state,
                ImagePointerState::SuppressNextClick
            ) {
                self.image_pointer_state = ImagePointerState::Idle;
                return;
            }
            let reference = if self.is_focus_mode() {
                self.footnote_reference_at_canvas(x, y)
            } else {
                self.citation_at_canvas(x, y)
            };
            if let Some(target) = reference {
                if self.is_focus_mode() {
                    self.cancel_text_selection();
                    self.focus_clicked_unit(x, y);
                } else if let Ok(Some(notes)) = self.classic_footnotes_at_canvas(x, y) {
                    self.classic_footnotes = notes;
                    self.classic_footnote_anchor_y = Some(position.y);
                }
                self.citation_popup_target = Some(target);
                self.ui.focus_footnotes_visible = true;
                response.ctx.request_repaint();
                return;
            }
            if let Some(hit) = self.media_reference_at_canvas(x, y) {
                if self.is_focus_mode() { self.focus_clicked_unit(x, y); }
                self.open_media_preview(&response.ctx, hit.source, hit.key);
                return;
            }
            if self.is_focus_mode()
                && let Some((origin, key)) = self
                    .focus_unit_at_canvas(x, y)
                    .and_then(|index| self.focus_units.get(index))
                    .and_then(|unit| unit.media_key.clone().map(|key| (unit.range.clone(), key)))
            {
                self.open_media_preview(&response.ctx, origin, key);
                return;
            }
            if let Some(target)=self.internal_link_at_canvas(x,y) {
                let is_toc_target = self
                    .reader
                    .toc_items()
                    .iter()
                    .any(|item| item.target.as_ref() == Some(&target));
                if !is_toc_target
                    && let Some(fragment) = target.fragment()
                    && let Some(section_index) = self.reader.section_index_for_href(&target)
                    && let Ok(section) = self.source.parse_section(section_index)
                    && let Some(preview) = rebook_app_core::media::resolve_anchor_preview(&section, fragment)
                {
                    self.anchor_preview = Some(preview);
                    response.ctx.request_repaint();
                    return;
                }
                self.go_to_toc("",&target);
                return;
            }
            if self.try_open_image_preview(&response.ctx, x, y) {
                return;
            }
            if self.is_focus_mode() {
                self.cancel_text_selection();
                self.focus_clicked_unit(x, y);
                return;
            }
            self.finish_text_selection(x, y, false);
            if self.selected_highlight_id.is_none() {
                self.focus_clicked_unit(x, y);
            }
        }
    }

    fn image_long_press_interaction(&mut self, response: &egui::Response, x: f32, y: f32) {
        let ctx = &response.ctx;
        let (primary_pressed, primary_down) = ctx.input(|input| {
            (
                input.pointer.primary_pressed(),
                input.pointer.primary_down(),
            )
        });
        let pointer = Pos2::new(x, y);
        if primary_pressed {
            self.selected_image = None;
            self.image_pointer_state = ImagePointerState::Idle;
            match self.image_at_canvas(x, y) {
                Ok(Some(image)) => {
                    self.image_pointer_state = ImagePointerState::Press(ImagePressCandidate {
                        started_at: Instant::now(),
                        origin: pointer,
                        image,
                        scroll_mode: self.is_scroll_mode(),
                    });
                }
                Ok(None) => {}
                Err(error) => self.error = Some(format!("Select image failed: {error}")),
            }
        }

        let now = Instant::now();
        let ready = matches!(
            &self.image_pointer_state,
            ImagePointerState::Press(candidate)
                if candidate.origin.distance(pointer) <= IMAGE_LONG_PRESS_MAX_TRAVEL
                    && now.saturating_duration_since(candidate.started_at)
                        >= IMAGE_LONG_PRESS_DURATION
        );
        if ready {
            let ImagePointerState::Press(candidate) =
                std::mem::replace(&mut self.image_pointer_state, ImagePointerState::Idle)
            else {
                unreachable!("ready long-press state must contain a candidate");
            };
            match SelectedImage::from_reader_image(&candidate.image, candidate.scroll_mode) {
                Ok(image) => {
                    self.cancel_text_selection();
                    self.selected_image = Some(image);
                    self.image_pointer_state = ImagePointerState::SuppressNextClick;
                    ctx.request_repaint();
                }
                Err(error) => self.error = Some(error.into()),
            }
        } else if matches!(
            &self.image_pointer_state,
            ImagePointerState::Press(candidate)
                if !primary_down
                    || candidate.origin.distance(pointer) > IMAGE_LONG_PRESS_MAX_TRAVEL
        ) {
            self.image_pointer_state = ImagePointerState::Idle;
        } else if let ImagePointerState::Press(candidate) = &self.image_pointer_state {
            let elapsed = now.saturating_duration_since(candidate.started_at);
            ctx.request_repaint_after(IMAGE_LONG_PRESS_DURATION.saturating_sub(elapsed));
        }
        if !primary_down && !response.clicked() {
            self.image_pointer_state = ImagePointerState::Idle;
        }
    }

    #[cfg(test)]
    pub(super) fn assert_translation_hover(&mut self, position: Pos2) {
        let ctx = egui::Context::default();
        let size = Vec2::new(800., 700.);
        let mut tip_center = None;
        for frame in 0..10 {
            let mut events = Vec::new();
            if frame == 0 || frame == 7 {
                events.push(egui::Event::PointerMoved(tip_center.unwrap_or(position)));
            }
            if frame == 8 {
                events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    source: egui::MouseWheelSource::Unknown,
                    phase: egui::TouchPhase::Move,
                    delta: egui::vec2(0., -60.),
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    time: Some(frame as f64 * 0.3),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (_, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
                    self.translation_tooltip(&response, 0.);
                    if frame >= 6 {
                        assert!(response.is_tooltip_open(), "tooltip closed at frame {frame}");
                        let id = response.id.with("translation-hover");
                        let (_, rect) = ctx.data(|d| d.get_temp::<(Pos2, Rect)>(id)).unwrap();
                        tip_center = Some(rect.center());
                    }
                },
            );
            output.textures_delta.clear();
        }
    }

    fn translation_tooltip(&mut self, response: &egui::Response, offset_x: f32) {
        let ctx = &response.ctx;
        let id = response.id.with("translation-hover");
        // Keep the anchor on the original glyph while scrolling a long tooltip.
        let previous = ctx.data(|data| data.get_temp::<(Pos2, Rect)>(id));
        let (pointer, down) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.any_down()));
        let retained = previous
            .filter(|(_, rect)| {
                response.is_tooltip_open() && pointer.is_some_and(|p| rect.expand(5.).contains(p))
            })
            .map(|(anchor, _)| anchor);
        let anchor = retained.or_else(|| response.hover_pos().filter(|_| !down));
        let Some(anchor) = anchor else { return };
        let point = self.pdf_document_point(anchor - response.rect.min - Vec2::new(offset_x, 0.));
        let Some(text) = self.overflow_at_canvas(point.x, point.y) else {
            return;
        };
        let mut target = response.clone();
        target.interact_rect = Rect::from_center_size(anchor, Vec2::splat(2.));
        let screen = ctx.content_rect();
        // Normal tooltip delays hide a tooltip on every wheel event. Once
        // inside it, let its ScrollArea handle the wheel without closing it.
        let tooltip = if retained.is_some() {
            egui::Tooltip::for_widget(&target)
        } else {
            egui::Tooltip::for_enabled(&target)
        };
        if let Some(shown) = tooltip
            .width((screen.width() - 24.).clamp(1., 420.))
            .show(|ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("translation", text.as_str()))
                    .max_height(screen.height() * 0.65)
                    .show(ui, |ui| ui.add(egui::Label::new(text.as_str()).wrap()));
            })
        {
            ctx.data_mut(|data| data.insert_temp(id, (anchor, shown.response.rect)));
        }
    }

    fn overflow_at_canvas(&mut self, x: f32, y: f32) -> Option<String> {
        if self.is_scroll_mode() {
            let (position, x, y) = self.scroll_page_coordinates(x, y)?;
            let entry = self
                .scroll_section
                .as_ref()?
                .pages
                .iter()
                .find(|p| p.position == position)?;
            return entry.page.overflow_translation_at(x, y).map(str::to_owned);
        }
        let spread = self.reader.current_spread().ok()?;
        spread
            .primary
            .overflow_translation_at(x - spread.primary_offset_x, y)
            .or_else(|| {
                spread
                    .secondary
                    .as_ref()?
                    .overflow_translation_at(x - spread.secondary_offset_x, y)
            })
            .map(str::to_owned)
    }

    fn image_at_canvas(
        &mut self,
        x: f32,
        y: f32,
    ) -> Result<Option<ReaderImage>, rebook_reader::ReaderError> {
        if self.is_scroll_mode() {
            let Some((position, page_x, page_y)) = self.scroll_page_coordinates(x, y) else {
                return Ok(None);
            };
            self.reader.image_at_page(position, page_x, page_y)
        } else {
            self.reader.image_at_current_spread(x, y)
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "decoded image dimensions are GPU-bounded and egui geometry uses f32"
    )]
    fn try_open_image_preview(&mut self, ctx: &egui::Context, x: f32, y: f32) -> bool {
        if !supports_image_preview(self.format, self.pdf_ocr.mode) {
            return false;
        }
        let image = match self.image_at_canvas(x, y) {
            Ok(Some(image)) => image,
            Ok(None) => return false,
            Err(error) => {
                self.error = Some(format!("打开图片预览失败：{error}"));
                return false;
            }
        };
        self.open_reader_image_preview(ctx, image)
    }

    fn open_reader_image_preview(&mut self, ctx: &egui::Context, mut image: ReaderImage) -> bool {
        if let Some(formula) = image.formula.as_ref() {
            let image_source = image.source.clone();
            match self.reader.render_formula(formula, 32.0, "#000000").and_then(formula_preview_image) {
                Ok(image) => {
                    self.open_color_image_preview(ctx, image, "reader-formula-preview");
                    if let Some(preview) = &mut self.image_preview {
                        preview.copy_text = Some(formula.copy_text().to_owned());
                        preview.formula = image_source.clone().map(|source| (source, formula.clone()));
                        preview.formula_notes = image_source
                            .as_ref()
                            .map(|source| self.semantic_source.formula_source_notes(source, formula))
                            .unwrap_or_default();
                        preview.notes_open = image_source.as_ref().is_some_and(|source|
                            !self.semantic_source.visible_math_source_notes(source, formula).is_empty());
                    }
                }
                Err(error) => self.error = Some(format!("Formula preview failed: {error}")),
            }
            return true;
        }
        if self.open_associated_image_preview(ctx, &image) { return true; }
        if let Some(origin) = &image.origin {
            match self.reader.original_image(origin) {
                Ok(original) => {
                    image.width = original.width;
                    image.height = original.height;
                    image.pixels = original.pixels;
                }
                Err(error) => {
                    self.error = Some(format!("预览原图失败：{error}"));
                    return false;
                }
            }
        }
        let (Ok(width), Ok(height)) = (usize::try_from(image.width), usize::try_from(image.height))
        else {
            self.error = Some("图片尺寸超出预览范围".into());
            return false;
        };
        let Some(byte_len) = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            self.error = Some("图片尺寸超出预览范围".into());
            return false;
        };
        if width == 0 || height == 0 || image.pixels.len() < byte_len {
            self.error = Some("图片数据不完整，无法预览".into());
            return false;
        }

        let color_image =
            egui::ColorImage::from_rgba_unmultiplied([width, height], &image.pixels[..byte_len]);
        self.open_color_image_preview(ctx, color_image, "reader-image-preview");
        true
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "GPU-bounded image dimensions are converted to egui's f32 geometry"
    )]
    fn open_color_image_preview(
        &mut self,
        ctx: &egui::Context,
        color_image: egui::ColorImage,
        texture_namespace: &str,
    ) {
        self.cancel_text_selection();
        self.close_focus_footnotes();
        self.selected_image = None;
        self.image_pointer_state = ImagePointerState::Idle;
        self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
        ctx.plugin::<egui::text_selection::LabelSelectionState>()
            .lock()
            .clear_selection();
        self.image_preview = Some(super::ImagePreview::new(
            ctx,
            color_image,
            texture_namespace,
        ));
        ctx.request_repaint();
    }

    pub(super) fn copy_shortcut(&mut self, ctx: &egui::Context, interaction_blocked: bool) {
        if self.thought_popup.is_some() && !self.preview_is_open() {
            return;
        }
        if self.media_preview_copy(ctx) {
            return;
        }
        if self
            .image_preview
            .as_ref()
            .is_some_and(|preview| preview.motion.is_closing())
        {
            return;
        }
        let text_edit_focused = ctx.text_edit_focused();
        let preview = self.preview_is_open();
        if !preview && (text_edit_focused || interaction_blocked) {
            return;
        }
        if !preview && self.ui.focus_footnotes_visible {
            if ctx.input_mut(|input| consume_copy_shortcut(input, &self.shortcuts.copy))
                && let Some(text) = self.active_popup_footnote_text(ctx)
            {
                ctx.copy_text(text.to_owned());
                self.show_copy_notice(ctx, false);
            }
            return;
        }
        let selected_image = self.selected_image.is_some();
        let selection_text = if !preview && !selected_image && self.selection_toolbar_visible {
            self.selection
                .as_ref()
                .map(|selection| selection.text.as_str())
                .filter(|text| !text.is_empty())
        } else {
            None
        };
        let focus_text = if !preview && !selected_image && selection_text.is_none() {
            focus_unit_copy_text(
                self.focus_body_accepts_shortcuts(interaction_blocked),
                text_edit_focused,
                self.current_focus_unit_is_image(),
                self.focus_units
                    .get(self.focus_unit_index)
                    .map(|unit| unit.clipboard_text.as_str()),
            )
        } else {
            None
        };
        if !preview && !selected_image && selection_text.is_none() && focus_text.is_none() {
            return;
        }
        // Decide ownership before consuming Copy, but allocate/copy pixels only
        // after an actual copy action. This method is also called on idle frames.
        if !ctx.input_mut(|input| consume_copy_shortcut(input, &self.shortcuts.copy)) {
            return;
        }
        let copied_image = if let Some(preview) = &self.image_preview {
            if let Some(latex) = preview
                .copy_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                ctx.copy_text(latex.to_owned());
                false
            } else {
                ctx.copy_image(preview.image.clone());
                true
            }
        } else if let Some(selected) = &self.selected_image {
            if let Some(latex) = selected
                .formula
                .as_ref().map(rebook_publication::MathSource::copy_text)
                .filter(|text| !text.trim().is_empty())
            {
                ctx.copy_text(latex.to_owned());
                false
            } else {
                let image = if let Some(origin) = &selected.origin {
                    match self.reader.original_image(origin) {
                        Ok(image) => egui::ColorImage::from_rgba_unmultiplied(
                            [image.width as usize, image.height as usize],
                            &image.pixels,
                        ),
                        Err(error) => {
                            self.error = Some(format!("复制原图失败：{error}"));
                            return;
                        }
                    }
                } else {
                    selected.color_image()
                };
                ctx.copy_image(image);
                true
            }
        } else {
            if let Some(text) = selection_text.or(focus_text) {
                ctx.copy_text(text.to_owned());
            }
            false
        };
        self.show_copy_notice(ctx, copied_image);
    }

    fn show_copy_notice(&mut self, ctx: &egui::Context, image: bool) {
        let message = if image {
            self.language
                .text("图片已复制到剪贴板", "Image copied to clipboard")
        } else {
            self.language.text("已复制到剪贴板", "Copied to clipboard")
        };
        self.notice_timer
            .show(&mut self.notice, message.into(), Instant::now());
        ctx.request_repaint_after(super::NOTICE_AUTO_DISMISS_DELAY);
    }

    fn selected_image_overlay(&self, ctx: &egui::Context, page_rect: Rect) {
        if self.is_focus_mode()
            && self.focus_style == crate::preferences::FocusStyle::SurroundingDim
        {
            return;
        }
        let offset = Vec2::new(self.preview_offset_x(page_rect.width()), 0.0);
        if self.is_focus_mode()
            && self.is_scroll_mode()
            && self
                .focus_units
                .get(self.focus_unit_index)
                .is_some_and(|unit| unit.is_image)
        {
            // Focus borders belong to the figure, not clipboard/preview selection.
            // Draw every associated image even after caption-only reflow.
            if let Some(layout) = &self.scroll_section
                && let Some(viewport) = self.scroll_viewport
            {
                let painter = ctx
                    .layer_painter(selected_image_layer_id())
                    .with_clip_rect(page_rect);
                for (position, bounds) in self.active_focus_image_bounds() {
                    if let Some(top) = layout.content_y_for_position(position, 0.0) {
                        let bounds = bounds.translate(Vec2::new(
                            page_rect.left() + offset.x,
                            page_rect.top() + top + self.scroll_content_padding(viewport.size.y)
                                - viewport.offset_y,
                        ));
                        if bounds.intersects(page_rect) {
                            painter.rect_stroke(
                                bounds,
                                2.0,
                                egui::Stroke::new(2.0, palette().accent),
                                egui::StrokeKind::Outside,
                            );
                        }
                    }
                }
            }
            return;
        }
        let Some(selected) = &self.selected_image else {
            return;
        };
        let bounds = if selected.scroll_mode {
            if !self.is_scroll_mode() {
                return;
            }
            let Some((page_top, viewport)) = self
                .scroll_section
                .as_ref()
                .and_then(|layout| layout.content_y_for_position(selected.position, 0.0))
                .zip(self.scroll_viewport)
            else {
                return;
            };
            selected.bounds.translate(Vec2::new(
                page_rect.left() + offset.x,
                page_rect.top() + page_top + self.scroll_content_padding(viewport.size.y)
                    - viewport.offset_y,
            ))
        } else {
            if self.is_scroll_mode() {
                return;
            }
            selected.bounds.translate(page_rect.min.to_vec2() + offset)
        };
        if !bounds.intersects(page_rect) {
            return;
        }

        let stroke = palette().accent;
        let painter = ctx
            .layer_painter(selected_image_layer_id())
            .with_clip_rect(page_rect);
        painter.rect_stroke(
            bounds,
            2.0,
            egui::Stroke::new(2.0, stroke),
            egui::StrokeKind::Outside,
        );
    }

    fn close_image_preview(&mut self, ctx: &egui::Context) {
        self.ui.focus_footnote_modifier_tap = ModifierTapState::Idle;
        if let Some(preview) = &mut self.image_preview {
            preview.motion.close(ctx);
        }
    }

    fn finish_closing_image_preview(&mut self) {
        self.image_preview = None;
        // Opening the preview clears the image selection used by the border.
        // Restore it from the current focus unit without moving the reader.
        if self.is_focus_mode() {
            self.sync_focus_selected_image();
        }
    }

    pub(super) fn toggle_table_chart(
        &mut self,
        ctx: &egui::Context,
        source: &rebook_publication::SourceRange,
    ) -> bool {
        if !self.semantic_source.toggle_chart(source) {
            return false;
        }
        self.semantic_layout.presentation_anchor = self.semantic_source.chart_anchor(source);
        self.refresh_semantic_layout();
        ctx.request_repaint();
        true
    }

    fn focus_passage_chart_target(&self) -> Option<(rebook_publication::SourceRange, usize)> {
        if !self.is_focus_mode() || !self.focus_units_ready { return None; }
        let unit = self.focus_units.get(self.focus_unit_index)?;
        if self.semantic_source.passage_chart_control(&unit.range).is_none()
            && (unit.is_image || unit.is_table || unit.text.trim().chars().take(16).count() < 16
                || self.plugin_settings.semantic_layout_image_endpoint().is_none())
        { return None; }
        Some((unit.range.clone(), unit.position.section_index))
    }

    fn visualize_current_block(&mut self, ctx: &egui::Context) {
        if let Some((source, _)) = self.current_focus_chart_control() {
            self.toggle_table_chart(ctx, &source);
        } else if let Some((source, index)) = self.focus_passage_chart_target() {
            // Translation may arrive after an on-demand result. An active
            // cache entry without a displayed image no longer matches the text.
            let result_is_stale = self.semantic_source.passage_chart_control(&source) == Some(true)
                && self.focus_units.get(self.focus_unit_index).is_some_and(|unit| !unit.is_image);
            if !result_is_stale && self.semantic_source.toggle_passage_chart(&source) {
                self.semantic_layout.presentation_anchor = Some(source);
                self.refresh_semantic_layout();
            } else {
                self.queue_passage_chart(index, source);
            }
            ctx.request_repaint();
        }
    }

    fn current_focus_chart_control(&self) -> Option<(rebook_publication::SourceRange, bool)> {
        if !self.is_focus_mode() || !self.focus_units_ready
            || self.reader.style().typesetting.mode != rebook_layout::TypesettingMode::Unified {
            return None;
        }
        let unit = self.focus_units.get(self.focus_unit_index)?;
        std::iter::once(&unit.range).chain(unit.paint_ranges.iter())
            .find_map(|range| self.semantic_source.chart_control(range))
    }

    fn image_preview_overlay(&mut self, ctx: &egui::Context) {
        if self.image_preview.as_mut().is_some_and(|preview| preview.show(ctx)) {
            self.finish_closing_image_preview();
            // Restore the selection border once after the popup releases its texture.
            ctx.request_repaint();
        }
    }

    fn feedback(&mut self, ctx: &egui::Context) {
        if let Some(error) = self.translation.error.clone() {
            if show_toast(
                ctx,
                "translation-error",
                &error,
                ToastKind::Error,
                Vec2::new(-18.0, 62.0),
                true,
            ) {
                self.dismiss_translation_notice();
            }
            return;
        }
        if let Some(error) = &self.error {
            show_toast(
                ctx,
                "reader-error",
                error,
                ToastKind::Error,
                Vec2::new(-18.0, 62.0),
                false,
            );
        } else if let Some(notice) = &self.notice {
            show_toast(
                ctx,
                "reader-notice",
                notice,
                ToastKind::Success,
                Vec2::new(-18.0, 62.0),
                false,
            );
        }
    }
}

pub(super) fn paint_toc_label(ui: &egui::Ui, rect: Rect, label: &str) -> bool {
    if rect.width() <= 0.0 {
        return false;
    }
    let color = palette().text;
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let painter = ui.painter();
    let (display_label, elided) = elide_text_to_width(label, rect.width(), |text| {
        painter
            .layout_no_wrap(text.to_owned(), font_id.clone(), color)
            .size()
            .x
    });
    let galley = painter.layout_no_wrap(display_label, font_id, color);
    painter.with_clip_rect(rect).galley(
        Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    elided
}

fn elide_text_to_width(
    label: &str,
    max_width: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> (String, bool) {
    const ELLIPSIS: &str = "…";

    if measure(label) <= max_width {
        return (label.to_owned(), false);
    }
    if measure(ELLIPSIS) > max_width {
        return (String::new(), true);
    }

    let mut boundaries = label
        .char_indices()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    boundaries.push(label.len());
    let (mut lower, mut upper) = (0, boundaries.len() - 1);
    while lower < upper {
        let middle = (lower + upper).div_ceil(2);
        let candidate = format!("{}…", &label[..boundaries[middle]]);
        if measure(&candidate) <= max_width {
            lower = middle;
        } else {
            upper = middle - 1;
        }
    }
    (format!("{}…", &label[..boundaries[lower]]), true)
}

pub(super) fn toc_label_rect(row: Rect, toggle: Rect) -> Rect {
    // Keep an arrow-sized leading slot even for leaf entries so labels align
    // with expandable rows instead of crowding the sidebar edge.
    let left = toggle.right() + 2.0;
    Rect::from_min_max(
        Pos2::new(left, row.top()),
        Pos2::new(row.right() - 8.0, row.bottom()),
    )
}

#[allow(clippy::cast_precision_loss)]
fn toc_row_top(row_index: usize, item_spacing: f32) -> f32 {
    row_index as f32 * (chrome::toc_row_height() + item_spacing)
}

#[allow(clippy::cast_precision_loss)]
fn toc_content_height(row_count: usize, item_spacing: f32) -> f32 {
    if row_count == 0 {
        0.0
    } else {
        row_count as f32 * (chrome::toc_row_height() + item_spacing) - item_spacing
    }
}

fn centered_toc_scroll_offset(row_index: usize, item_spacing: f32, viewport_height: f32) -> f32 {
    toc_row_top(row_index, item_spacing) - (viewport_height - chrome::toc_row_height()).max(0.0) * 0.5
}

fn toc_navigation_keeps_bottom_offset(
    viewport: Rect,
    content_height: f32,
    row_index: usize,
    item_spacing: f32,
) -> bool {
    let maximum_offset = (content_height - viewport.height()).max(0.0);
    viewport.max.y + 1.0 >= content_height
        && centered_toc_scroll_offset(row_index, item_spacing, viewport.height()) + 1.0
            >= maximum_offset
}

fn footnote_popup_side_bounds(content_right: f32, viewport_right: f32) -> Option<(f32, f32, f32)> {
    let x = content_right + 12.0;
    let maximum = (viewport_right - x - 16.0).min(480.0);
    (maximum > 32.0).then_some((x, 240.0_f32.min(maximum), maximum))
}

fn footnote_popup_sidebar_bounds(content_right: f32, viewport: Rect) -> Option<(f32, f32, f32)> {
    let available = viewport.width() - 32.0;
    if available <= 32.0 {
        return None;
    }
    let minimum = 240.0_f32.min(available);
    let x = (content_right + 12.0)
        .min(viewport.right() - minimum - 16.0)
        .max(viewport.left() + 16.0);
    let maximum = (viewport.right() - x - 16.0).min(480.0);
    Some((x, minimum, maximum))
}

fn footnote_popup_width(
    layouts: &[std::sync::Arc<super::footnote_layout::FootnoteLayout>],
    minimum: f32,
    maximum: f32,
) -> f32 {
    if layouts.iter().any(|layout| layout.wrapped) {
        return maximum;
    }
    let content = layouts
        .iter()
        .map(|layout| layout.content_width)
        .fold(0.0_f32, f32::max);
    (content + 24.0 + 8.0).ceil().clamp(minimum, maximum)
}

fn footnote_row_key(scroll_key: egui::Id, note: &super::FocusFootnote) -> egui::Id {
    let owner = note
        .reference()
        .map(|(source, _)| rebook_publication::source_block_identity(&source));
    let slot = note
        .stable_id
        .unwrap_or_else(|| egui::Id::unique((note.number, note.citation.is_some())));
    scroll_key.with(("footnote-entry", owner, slot))
}

fn footnote_wheel_delta(input: &egui::InputState) -> f32 {
    input
        .raw
        .events
        .iter()
        .filter_map(|event| match event {
            egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if !modifiers.ctrl && !modifiers.command => Some(
                delta.y
                    * match unit {
                        egui::MouseWheelUnit::Point => 1.0,
                        egui::MouseWheelUnit::Line => 50.0,
                        egui::MouseWheelUnit::Page => 240.0,
                    },
            ),
            _ => None,
        })
        .sum()
}

fn footnote_scroll_area(maximum_body_height: f32) -> egui::ScrollArea {
    // Area remembers its previous size, and horizontal_top starts with a short
    // row. Neither should limit this popup before its contents reach the cap.
    // auto_shrink keeps short popups content-sized despite this viewport floor.
    egui::ScrollArea::vertical()
        .id_salt("focus-footnotes-scroll")
        .max_height(maximum_body_height)
        .min_scrolled_height(maximum_body_height)
        .auto_shrink([false, true])
}

fn update_toc_scroll_marker(
    marker: &mut Option<String>,
    preserve_bottom_after_navigation: bool,
    current_active: Option<&str>,
    rendered_active: Option<String>,
    should_auto_scroll: bool,
    active_row_found: bool,
) {
    if preserve_bottom_after_navigation {
        *marker = current_active.map(str::to_owned);
    } else if rendered_active.is_none() || (should_auto_scroll && active_row_found) {
        *marker = rendered_active;
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn stable_virtual_row_range(
    viewport: Rect,
    row_stride: f32,
    total_rows: usize,
) -> std::ops::Range<usize> {
    let min_row = ((viewport.min.y.max(0.0) / row_stride).floor() as usize).min(total_rows);
    let max_row = ((viewport.max.y.max(0.0) / row_stride).ceil() as usize)
        .saturating_add(1)
        .min(total_rows)
        .max(min_row);
    min_row..max_row
}

pub(super) fn toc_toggle_button(
    ui: &mut egui::Ui,
    center: Pos2,
    id: &str,
    expanded: bool,
    collapse_text: &str,
    expand_text: &str,
) -> bool {
    let rect = Rect::from_center_size(center, Vec2::splat(26.0));
    let response = ui
        .interact(rect, ui.scope_id().with(("toc-toggle", id)), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .action_tip(if expanded { collapse_text } else { expand_text });
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, crate::ui::navigation_fill(&response, false));
    }
    paint_icon(
        ui,
        Rect::from_center_size(center, Vec2::splat(15.0)),
        if expanded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        palette().text,
    );
    response.clicked()
}

fn assistant_composer_keys(
    ui: &mut egui::Ui,
    input_id: egui::Id,
    initial_suggestion_count: usize,
) -> AssistantComposerKeys {
    let input_had_focus = ui.memory(|memory| memory.has_focus(input_id));
    let (arrow_down, arrow_up, tab, enter) = ui.input(|input| {
        (
            input.key_pressed(egui::Key::ArrowDown),
            input.key_pressed(egui::Key::ArrowUp),
            input.key_pressed(egui::Key::Tab),
            input.key_pressed(egui::Key::Enter),
        )
    });
    if input_had_focus && initial_suggestion_count > 0 {
        ui.input_mut(|input| {
            if arrow_down {
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
            }
            if arrow_up {
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
            }
            if tab {
                input.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
            }
            if enter {
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
            }
        });
    }
    AssistantComposerKeys {
        input_had_focus,
        initial_suggestion_count,
        movement: if arrow_down {
            AssistantSuggestionMovement::Forward
        } else if arrow_up {
            AssistantSuggestionMovement::Backward
        } else {
            AssistantSuggestionMovement::None
        },
        acceptance: if tab {
            AssistantSuggestionAcceptance::Tab
        } else if enter {
            AssistantSuggestionAcceptance::Enter
        } else {
            AssistantSuggestionAcceptance::None
        },
    }
}

fn assistant_keyboard_scroll_input(
    ui: &mut egui::Ui,
    input_text: &str,
    cursor_char_index: usize,
    references: &[ChatReference],
) -> Option<f32> {
    (!assistant_suggestions_active(input_text, cursor_char_index, references)).then(|| {
        ui.input_mut(|input| {
            if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                -ASSISTANT_KEYBOARD_SCROLL_STEP
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                ASSISTANT_KEYBOARD_SCROLL_STEP
            } else {
                0.0
            }
        })
    })
}

fn assistant_suggestions_active(
    input_text: &str,
    cursor_char_index: usize,
    references: &[ChatReference],
) -> bool {
    chat_reference_token(input_text, cursor_char_index, references).is_some()
        || !chat_command_suggestions(input_text).is_empty()
}

fn active_suggestion_count(references: &[ChatReference], commands: &[ChatCommand]) -> usize {
    if references.is_empty() {
        commands.len()
    } else {
        references.len()
    }
}

fn chat_reference_chips(
    ui: &mut egui::Ui,
    references: &[ChatReference],
    language: crate::preferences::AppLanguage,
) -> Option<String> {
    if references.is_empty() {
        return None;
    }
    let mut removed = None;
    ui.horizontal_wrapped(|ui| {
        for reference in references {
            let kind = chat_reference_kind_label(language, reference.kind);
            let label = format!("{kind} · {}  ×", reference.label);
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(label)
                            .size(crate::ui::scaled_font_size(10.5))
                            .color(palette().accent_text),
                    )
                    .fill(palette().accent_soft)
                    .stroke(egui::Stroke::new(1.0, palette().border))
                    .corner_radius(10),
                )
                .on_hover_text(&reference.description)
                .clicked()
            {
                removed = Some(reference.id.clone());
            }
        }
    });
    ui.add_space(3.0);
    removed
}

/// What a click on a pasted-image thumbnail asked for.
enum PendingImageAction {
    Remove(usize),
    Preview(egui::ColorImage),
}

/// Thumbnails of the images pasted into the composer. Clicking one opens the
/// same full-size preview the transcript uses; the cross removes it.
fn chat_pending_image_chips(
    ui: &mut egui::Ui,
    pending: &mut [crate::plugins::chat_media::PendingChatImage],
    language: crate::preferences::AppLanguage,
) -> Option<PendingImageAction> {
    if pending.is_empty() {
        return None;
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (index, image) in pending.iter_mut().enumerate() {
            if let Some(chip) = chat_pending_image_chip(ui, index, image, language) {
                action = Some(chip);
            }
        }
    });
    ui.add_space(3.0);
    action
}

/// One chip: the thumbnail and the cross that removes it, laid out together so
/// a row can never end with the thumbnail and start with a stray cross. The
/// wrapped row places a chip by the size it asks for, so the chip reserves the
/// size its own contents will take.
fn chat_pending_image_chip(
    ui: &mut egui::Ui,
    index: usize,
    image: &mut crate::plugins::chat_media::PendingChatImage,
    language: crate::preferences::AppLanguage,
) -> Option<PendingImageAction> {
    let texture = image.texture(ui.ctx());
    let thumbnail = image.thumbnail_size();
    let mut action = None;
    ui.allocate_ui_with_layout(
        pending_image_chip_size(ui, thumbnail),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            // egui takes the declared texture size as the aspect ratio, so the
            // chip is bounded by `max_size` instead of being squashed square.
            let response = ui
                .add(
                    egui::Image::new((texture.id(), thumbnail))
                        .max_size(Vec2::splat(ASSISTANT_PENDING_IMAGE_SIZE))
                        .corner_radius(6)
                        .sense(egui::Sense::click()),
                )
                .action_tip(language.text("查看大图", "View full size"));
            if response.clicked()
                && let Ok(preview) = image.image().preview_image()
            {
                action = Some(PendingImageAction::Preview(preview));
            }
            if crate::ui::small_icon_button(ui, Icon::X)
                .action_tip(language.text("移除图片", "Remove image"))
                .clicked()
            {
                action = Some(PendingImageAction::Remove(index));
            }
        },
    );
    action
}

/// The room one chip takes: the thumbnail at the size `Image::max_size` draws
/// it, the gap, and the cross.
fn pending_image_chip_size(ui: &egui::Ui, thumbnail: Vec2) -> Vec2 {
    let max = Vec2::splat(ASSISTANT_PENDING_IMAGE_SIZE);
    let scale = (max.x / thumbnail.x).min(max.y / thumbnail.y).min(1.0);
    let drawn = thumbnail * scale;
    let cross = crate::ui::SMALL_ICON_BUTTON_SIZE;
    Vec2::new(
        drawn.x + ui.spacing().item_spacing.x + cross,
        drawn.y.max(cross),
    )
}

fn chat_reference_kind_label(
    language: crate::preferences::AppLanguage,
    kind: ChatReferenceKind,
) -> &'static str {
    match (language.resolved(), kind) {
        (crate::preferences::AppLanguage::SimplifiedChinese, ChatReferenceKind::Book) => "全文",
        (crate::preferences::AppLanguage::SimplifiedChinese, ChatReferenceKind::Section) => "章节",
        (crate::preferences::AppLanguage::SimplifiedChinese, ChatReferenceKind::Paragraph) => {
            "段落"
        }
        (crate::preferences::AppLanguage::English, ChatReferenceKind::Book) => "Book",
        (crate::preferences::AppLanguage::English, ChatReferenceKind::Section) => "Chapter",
        (crate::preferences::AppLanguage::English, ChatReferenceKind::Paragraph) => "Paragraph",
        (crate::preferences::AppLanguage::System, _) => unreachable!(),
    }
}

fn assistant_suggestion_popup(
    ui: &egui::Ui,
    anchor: Rect,
    references: &[ChatReference],
    commands: &[ChatCommand],
    selected_index: usize,
    language: crate::preferences::AppLanguage,
) -> (Option<ChatReference>, Option<ChatCommand>, Option<usize>) {
    let mut picked_reference = None;
    let mut picked_command = None;
    let mut hovered_index = None;
    let context = ui.ctx().clone();
    let frame = egui::Frame::new()
        .fill(palette().surface)
        .stroke(egui::Stroke::new(1.0, palette().border))
        .corner_radius(8)
        .inner_margin(4);
    let popup_width = (anchor.width() - frame.total_margin().sum().x).max(1.0);
    egui::Area::new(egui::Id::unique("assistant-chat-suggestions"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(Pos2::new(anchor.left(), anchor.top() - 7.0))
        .show(&context, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(popup_width);
                if references.is_empty() {
                    for (index, command) in commands.iter().enumerate() {
                        let label = format!("{}  {}", command.name, command.description);
                        let response =
                            navigation_text_button(ui, &label, index == selected_index);
                        if response.hovered() {
                            hovered_index = Some(index);
                        }
                        if response.clicked() {
                            picked_command = Some(*command);
                        }
                    }
                } else {
                    for (index, reference) in references.iter().enumerate() {
                        let label = chat_reference_suggestion_label(reference, language);
                        let response = navigation_text_button(ui, &label, index == selected_index)
                            .on_hover_text(&reference.description);
                        if response.hovered() {
                            hovered_index = Some(index);
                        }
                        if response.clicked() {
                            picked_reference = Some(reference.clone());
                        }
                    }
                }
            });
        });
    (picked_reference, picked_command, hovered_index)
}

fn chat_reference_suggestion_label(
    reference: &ChatReference,
    language: crate::preferences::AppLanguage,
) -> String {
    let kind = chat_reference_kind_label(language, reference.kind);
    if reference.kind != ChatReferenceKind::Book {
        return format!("{kind}  {}", reference.label);
    }
    let fallback = match language.resolved() {
        crate::preferences::AppLanguage::SimplifiedChinese => "整本书",
        crate::preferences::AppLanguage::English => "Entire book",
        crate::preferences::AppLanguage::System => unreachable!(),
    };
    if reference.description == fallback {
        kind.to_owned()
    } else {
        format!("{kind}  {}", reference.description)
    }
}

fn assistant_input_row_height(ui: &egui::Ui) -> f32 {
    ASSISTANT_INPUT_HEIGHT
        .max(ui.spacing().interact_size.y)
        .max(ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().extra_text_line_spacing)
}

fn centered_assistant_text_edit(
    ui: &mut egui::Ui,
    input: &mut String,
    input_id: egui::Id,
    width: f32,
    row_height: f32,
    hint_text: &str,
) -> egui::text_edit::TextEditOutput {
    let line_height =
        ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().extra_text_line_spacing;
    let visual_rows = if input.is_empty() {
        1
    } else {
        ui.painter()
            .layout(
                input.clone(),
                egui::TextStyle::Body.resolve(ui.style()),
                palette().text,
                width,
            )
            .rows
            .len()
            .max(1)
    };
    // A finite atom width selects Truncate for the hint, overriding the multiline
    // TextEdit's Wrap mode without changing how the editable text wraps.
    let hint = RichText::new(hint_text)
        .text_style(egui::TextStyle::Body)
        .atom_max_size(Vec2::new(width, f32::INFINITY));
    let editor = egui::TextEdit::multiline(input)
        .id(input_id)
        .desired_width(width)
        .desired_rows(1)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .hint_text(hint);
    let visible_rows = u8::try_from(visual_rows.min(4)).unwrap_or(4);
    if visible_rows == 1 {
        return editor
            .min_size(Vec2::new(0.0, row_height))
            .align(egui::Align2::LEFT_CENTER)
            .show(ui);
    }
    let input_height = line_height * f32::from(visible_rows);
    egui::ScrollArea::vertical()
        .id_salt((input_id, "scroll"))
        .max_width(width)
        .max_height(input_height)
        .min_scrolled_width(width)
        .min_scrolled_height(input_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(width);
            editor.align(egui::Align2::LEFT_TOP).show(ui)
        })
        .inner
}

fn compact_input_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(palette().surface)
        .stroke(egui::Stroke::new(1.0, palette().border))
        .corner_radius(9)
        .inner_margin(egui::Margin::symmetric(8, 4))
}

fn focus_assistant_frame(inner_margin: egui::Margin) -> egui::Frame {
    egui::Frame::new()
        .fill(palette().surface)
        .stroke(egui::Stroke::new(1.0, palette().border))
        .corner_radius(12)
        .inner_margin(inner_margin)
        .shadow(egui::Shadow {
            offset: [0, 5],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(36),
        })
}

fn focus_data_indicator(ui: &mut egui::Ui, icon: Icon, hover_text: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::click());
    let fill = if response.hovered() {
        palette().accent_soft
    } else {
        palette().surface.gamma_multiply(0.94)
    };
    ui.painter().circle(
        rect.center(),
        15.0,
        fill,
        egui::Stroke::new(1.0, palette().border),
    );
    paint_icon(
        ui,
        rect.shrink(6.5),
        icon,
        palette()
            .accent
            .gamma_multiply(if response.hovered() { 1.0 } else { 0.72 }),
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), hover_text));
    response.action_tip(hover_text).clicked()
}

fn focus_unit_index_for_scroll_offset(
    rects: impl IntoIterator<Item = Rect>,
    offset: f32,
    viewport_height: f32,
) -> Option<usize> {
    rects
        .into_iter()
        .enumerate()
        .map(|(index, rect)| {
            let target = focus_unit_target_offset_for_rect(rect, viewport_height);
            (index, (target - offset).abs())
        })
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(index, _)| index)
}

fn focus_toolbar_circle_button(ui: &mut egui::Ui, icon: Icon, active: bool) -> egui::Response {
    let size = egui::vec2(34.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let pal = palette();
        let enabled = ui.is_enabled();
        let radius = rect.width() * 0.5;
        let painter = ui.painter();
        painter.add(
            egui::epaint::Shadow {
                offset: [0, 2],
                blur: 8,
                spread: 0,
                color: Color32::from_black_alpha(if enabled { 34 } else { 16 }),
            }
            .as_shape(rect, egui::CornerRadius::same(radius.round() as u8)),
        );
        let fill = if active {
            pal.accent_soft
        } else if response.hovered() && enabled {
            pal.surface_muted
        } else {
            pal.surface
        };
        let border = if active { pal.accent } else { pal.border };
        painter.circle(rect.center(), radius, fill, egui::Stroke::new(1.0, border));
        let tint = if !enabled {
            pal.text.gamma_multiply(0.35)
        } else if active || response.hovered() {
            pal.accent_text
        } else {
            pal.text
        };
        crate::ui::paint_icon(
            ui,
            Rect::from_center_size(rect.center(), egui::vec2(18.0, 18.0)),
            icon,
            tint,
        );
    }
    if ui.is_enabled() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub(super) fn table_chart_toggle_button(
    ui: &mut egui::Ui,
    language: AppLanguage,
    active: bool,
    shortcut: Option<&egui::KeyboardShortcut>,
) -> egui::Response {
    let label = if active {
        language.text("还原表格", "Restore table")
    } else {
        language.text("可视化表格", "Visualize table")
    };
    let response = icon_button(ui, if active { Icon::Table } else { Icon::Chart })
        .action_tip(crate::ui::ActionTip::keys(label, shortcut.map_or(&[], std::slice::from_ref)));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    response
}

fn truncate_lines_preview(text: &str, max_lines: usize) -> String {
    let max_chars = max_lines * 34;
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn focus_side_overlay_bounds(content_right: f32, right_edge: f32, max_width: f32) -> (f32, f32) {
    let x = content_right + FOCUS_OVERLAY_GAP;
    let width = (right_edge - x - FOCUS_OVERLAY_INSET).min(max_width);
    (x, width)
}

fn focus_actions_overlay_y(note_open: bool, anchor_y: f32, viewport: Rect) -> f32 {
    if !note_open {
        // 5 circular buttons (34pt) + 4 gaps (8pt) = 202pt total height.
        let toolbar_height = 5.0 * 34.0 + 4.0 * 8.0;
        return (anchor_y - toolbar_height * 0.5).clamp(
            viewport.top() + 12.0,
            (viewport.bottom() - toolbar_height - 12.0).max(viewport.top() + 12.0),
        );
    }
    let estimated_height = ASSISTANT_INPUT_HEIGHT + 12.0;
    (anchor_y - estimated_height / 2.0).clamp(
        viewport.top() + 12.0,
        (viewport.bottom() - estimated_height - 12.0).max(viewport.top() + 12.0),
    )
}

fn selection_popover_frame(inner_margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(palette().surface)
        .stroke(egui::Stroke::new(1.0, palette().border))
        .corner_radius(10)
        .inner_margin(inner_margin)
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(28),
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotationEditorAction {
    None,
    Save,
    Cancel,
}

fn annotation_submit_requested(ui: &egui::Ui, id: egui::Id, note: &str) -> bool {
    if note.trim().is_empty() || !ui.memory(|memory| memory.has_focus(id)) {
        return false;
    }
    let composing = egui::TextEdit::load_state(ui.ctx(), id)
        .is_some_and(|state| state.is_ime_composing());
    if composing || ui.input(|input| input.events.iter().any(|event| {
        matches!(event, egui::Event::Ime(egui::ImeEvent::Preedit { .. } | egui::ImeEvent::Commit(_)))
    })) {
        return false;
    }
    ui.input_mut(|input| thought_key(input, egui::Key::Enter, false))
}

enum ThoughtCardAction {
    Activate(usize),
    Edit(String),
    Delete(String),
    SaveEdit,
    Add,
    SaveNew(String),
}

fn thought_popup_id() -> egui::Id {
    egui::Id::unique("reader-thought-popup")
}

fn thought_key(input: &mut egui::InputState, key: egui::Key, allow_repeat: bool) -> bool {
    let mut requested = false;
    input.events.retain(|event| {
        if let egui::Event::Key {
            key: pressed,
            pressed: true,
            repeat,
            modifiers,
            ..
        } = event
            && *pressed == key
            && modifiers.matches_exact(egui::Modifiers::NONE)
        {
            requested |= allow_repeat || !repeat;
            return false;
        }
        true
    });
    requested
}

fn thought_card_frame() -> egui::Frame {
    let p = palette();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(egui::Stroke::new(1.0, p.border.gamma_multiply(0.8)))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .shadow(egui::Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(28),
        })
}

fn classic_thought_container_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(68, 68, 70, 242))
        .stroke(egui::Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(255, 255, 255, 20),
        ))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(16, 14))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(45),
        })
}

fn classic_thought_divider(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 17.0), egui::Sense::hover());
    let center = rect.center();
    let half_line = Vec2::new(rect.width() * 0.25, 0.0);
    ui.painter().line_segment(
        [center - half_line, center + half_line],
        egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
    );
}

fn classic_thought_icon_button(ui: &mut egui::Ui, glyph: Icon) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::splat(crate::ui::SMALL_ICON_BUTTON_SIZE),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let fill = if response.is_pointer_button_down_on() {
            Color32::from_rgba_unmultiplied(255, 255, 255, 40)
        } else if response.hovered() {
            Color32::from_rgba_unmultiplied(255, 255, 255, 24)
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(6), fill);
        }
        let color = if response.hovered() {
            Color32::from_rgb(255, 255, 255)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 165)
        };
        paint_icon(
            ui,
            Rect::from_center_size(rect.center(), Vec2::splat(18.0)),
            glyph,
            color,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), glyph.name())
    });
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn classic_thought_row(
    ui: &mut egui::Ui,
    id: &str,
    note: &str,
    draft: Option<&mut AnnotationDraft>,
    actions_enabled: bool,
    language: AppLanguage,
    action: &mut Option<ThoughtCardAction>,
) {
    ui.set_min_width(ui.available_width());
    if let Some(draft) = draft {
        if ui
            .add_enabled_ui(actions_enabled, |ui| {
                classic_thought_editor(ui, draft, language)
            })
            .inner
            == AnnotationEditorAction::Save
        {
            *action = Some(ThoughtCardAction::SaveEdit);
        }
    } else {
        thought_text_with_actions(
            ui,
            id,
            note,
            CLASSIC_THOUGHT_TEXT,
            actions_enabled,
            language,
            classic_thought_icon_button,
            action,
        );
    }
}

fn thought_card(
    ui: &mut egui::Ui,
    id: &str,
    note: &str,
    active: bool,
    draft: Option<&mut AnnotationDraft>,
    actions_enabled: bool,
    language: AppLanguage,
    action: &mut Option<ThoughtCardAction>,
) -> Rect {
    thought_card_frame()
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if let Some(draft) = draft {
                if ui
                    .add_enabled_ui(actions_enabled, |ui| {
                        focus_annotation_editor(ui, draft, language)
                    })
                    .inner
                    == AnnotationEditorAction::Save
                {
                    *action = Some(ThoughtCardAction::SaveEdit);
                }
            } else if active {
                thought_text_with_actions(
                    ui,
                    id,
                    note,
                    palette().text,
                    actions_enabled,
                    language,
                    small_icon_button,
                    action,
                );
            } else {
                ui.add(thought_text(note, palette().text));
            }
        })
        .response
        .rect
}

fn thought_text(note: &str, color: Color32) -> egui::Label {
    egui::Label::new(
        RichText::new(note)
            .size(crate::ui::scaled_font_size(13.0))
            .color(color),
    )
    .wrap()
    .selectable(false)
}

#[allow(
    clippy::too_many_arguments,
    reason = "both modes use the same row with their own colors and buttons"
)]
fn thought_text_with_actions(
    ui: &mut egui::Ui,
    id: &str,
    note: &str,
    color: Color32,
    enabled: bool,
    language: AppLanguage,
    button: fn(&mut egui::Ui, Icon) -> egui::Response,
    action: &mut Option<ThoughtCardAction>,
) {
    let button_size = crate::ui::SMALL_ICON_BUTTON_SIZE;
    let buttons_width = button_size * 2.0;
    let gap = 4.0;
    let width = ui.available_width();
    let text_width = (width - buttons_width - gap).max(1.0);
    let line_height = ui.fonts_mut(|fonts| {
        fonts.row_height(&egui::FontId::proportional(crate::ui::scaled_font_size(
            13.0,
        )))
    });
    let first_row_height = button_size.max(line_height);
    ui.allocate_ui_with_layout(
        Vec2::new(width, first_row_height),
        egui::Layout::left_to_right(egui::Align::TOP),
        |ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(text_width, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_width(text_width);
                    ui.add_space((first_row_height - line_height) * 0.5);
                    ui.add(thought_text(note, color));
                },
            );
            ui.allocate_ui_with_layout(
                Vec2::new(buttons_width, first_row_height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_enabled_ui(enabled, |ui| {
                        if button(ui, Icon::X)
                            .action_tip(language.text("删除", "Delete"))
                            .clicked()
                        {
                            *action = Some(ThoughtCardAction::Delete(id.to_owned()));
                        }
                        if button(ui, Icon::Pencil)
                            .action_tip(language.text("编辑", "Edit"))
                            .clicked()
                        {
                            *action = Some(ThoughtCardAction::Edit(id.to_owned()));
                        }
                    });
                },
            );
        },
    );
}

fn classic_thought_editor(
    ui: &mut egui::Ui,
    draft: &mut AnnotationDraft,
    language: AppLanguage,
) -> AnnotationEditorAction {
    ui.scope(|ui| {
        let visuals = ui.visuals_mut();
        visuals.override_text_color = Some(CLASSIC_THOUGHT_TEXT);
        visuals.weak_text_color = Some(CLASSIC_THOUGHT_HINT);
        visuals.text_cursor.stroke.color = CLASSIC_THOUGHT_TEXT;
        visuals.selection.bg_fill = CLASSIC_THOUGHT_SELECTION;
        visuals.selection.stroke.color = CLASSIC_THOUGHT_TEXT;
        annotation_input(
            ui,
            draft,
            language,
            crate::ui::ICON_BUTTON_SIZE,
            classic_thought_icon_button,
        )
    })
    .inner
}

fn focus_annotation_editor(
    ui: &mut egui::Ui,
    draft: &mut AnnotationDraft,
    language: crate::preferences::AppLanguage,
) -> AnnotationEditorAction {
    annotation_input(ui, draft, language, TOOLBAR_CONTROL_SIZE, icon_button)
}

fn annotation_input(
    ui: &mut egui::Ui,
    draft: &mut AnnotationDraft,
    language: AppLanguage,
    control_size: f32,
    save_button: fn(&mut egui::Ui, Icon) -> egui::Response,
) -> AnnotationEditorAction {
    let text_color = ui
        .visuals()
        .override_text_color
        .unwrap_or_else(|| palette().text);
    let input_id = ui.make_persistent_id("focus-annotation-input");
    let mut action = if annotation_submit_requested(ui, input_id, &draft.note) {
        AnnotationEditorAction::Save
    } else {
        AnnotationEditorAction::None
    };
    let mut input_response = None;
    ui.spacing_mut().item_spacing.x = 4.0;
    ui.horizontal(|ui| {
        let text_width = (ui.available_width() - control_size - 6.0).max(48.0);
        let line_height =
            ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().extra_text_line_spacing;
        let visual_rows = if draft.note.is_empty() {
            1
        } else {
            ui.painter()
                .layout(
                    draft.note.clone(),
                    egui::TextStyle::Body.resolve(ui.style()),
                    text_color,
                    text_width,
                )
                .rows
                .len()
                .max(1)
        };
        let visible_rows = u8::try_from(visual_rows.min(4)).unwrap_or(4);
        let (min_editor_height, text_align) = if visible_rows == 1 {
            (control_size, egui::Align2::LEFT_CENTER)
        } else {
            (0.0, egui::Align2::LEFT_TOP)
        };
        let input_height = (line_height * f32::from(visible_rows)).max(min_editor_height);
        let output = egui::ScrollArea::vertical()
            .id_salt("focus-annotation-scroll")
            .max_width(text_width)
            .max_height(input_height)
            .min_scrolled_width(text_width)
            .min_scrolled_height(input_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(text_width);
                egui::TextEdit::multiline(&mut draft.note)
                    .id(input_id)
                    .desired_width(text_width)
                    .desired_rows(1)
                    .min_size(Vec2::new(0.0, min_editor_height))
                    .align(text_align)
                    .frame(egui::Frame::NONE)
                    .margin(egui::Margin::ZERO)
                    .text_color(text_color)
                    .hint_text(
                        language.text("写下这一刻的想法", "Write down what you are thinking"),
                    )
                    .show(ui)
            });
        input_response = Some(output.inner.response.response.clone());
        ui.add_enabled_ui(!draft.note.trim().is_empty(), |ui| {
            if save_button(ui, Icon::SelectionNote)
                .action_tip(language.text("保存想法", "Save note"))
                .clicked()
            {
                action = AnnotationEditorAction::Save;
            }
        });
    });
    if draft.focus_pending {
        input_response
            .expect("focus annotation input is always rendered")
            .request_focus();
        draft.focus_pending = false;
    }
    action
}

fn annotation_editor(
    ui: &mut egui::Ui,
    draft: &mut AnnotationDraft,
    language: crate::preferences::AppLanguage,
) -> AnnotationEditorAction {
    ui.set_width(312.0);
    let mut action = annotation_text_editor(ui, draft, language);
    ui.add_space(10.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui.add_enabled_ui(!draft.note.trim().is_empty(), |ui| {
            dialog_action_button(ui, language.text("保存", "Save"), true)
        }).inner.clicked() {
            action = AnnotationEditorAction::Save;
        }
    });
    action
}

fn annotation_text_editor(
    ui: &mut egui::Ui,
    draft: &mut AnnotationDraft,
    language: crate::preferences::AppLanguage,
) -> AnnotationEditorAction {
    let input_id = ui.make_persistent_id("selection-annotation-input");
    let submitted = annotation_submit_requested(ui, input_id, &draft.note);
    let mut close_clicked = false;
    let input = egui::Frame::new()
        .fill(palette().surface)
        .corner_radius(7)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.horizontal_top(|ui| {
                let text_width = (ui.available_width() - 32.0).max(1.0);
                let input = ui.add_sized(
                    [text_width, 72.0],
                    egui::TextEdit::multiline(&mut draft.note)
                        .id(input_id)
                        .frame(egui::Frame::NONE)
                        .margin(0)
                        .text_color(palette().text)
                        .hint_text(
                            language.text("写下这一刻的想法", "Write down what you are thinking"),
                        ),
                );
                close_clicked = small_icon_button(ui, Icon::X)
                    .action_tip(language.text("关闭", "Close"))
                    .clicked();
                input
            })
            .inner
        })
        .inner;
    if draft.focus_pending {
        input.request_focus();
        draft.focus_pending = false;
    }
    if close_clicked {
        AnnotationEditorAction::Cancel
    } else if submitted {
        AnnotationEditorAction::Save
    } else {
        AnnotationEditorAction::None
    }
}

fn clipped_annotation_action_text(value: &str) -> String {
    let mut clipped = value.chars().take(48).collect::<String>();
    if value.chars().count() > 48 {
        clipped.push('…');
    }
    clipped
}

fn capture_clicked_citation(current: &mut Option<String>, clicked: Option<String>) {
    if let Some(locator) = clicked {
        *current = Some(locator);
    }
}

fn auto_scroll_assistant_selection(
    ctx: &egui::Context,
    output: &egui::containers::scroll_area::ScrollAreaOutput<()>,
) {
    let has_label_selection = ctx
        .plugin::<egui::text_selection::LabelSelectionState>()
        .lock()
        .has_selection();
    let Some((pointer, stable_dt)) = ctx.input(|input| {
        (has_label_selection && input.pointer.primary_down())
            .then(|| {
                input
                    .pointer
                    .interact_pos()
                    .map(|pointer| (pointer, input.stable_dt))
            })
            .flatten()
    }) else {
        return;
    };
    let delta = assistant_selection_autoscroll_delta(pointer, output.inner_rect, stable_dt);
    if delta == 0.0 {
        return;
    }

    let max_offset = (output.content_size.y - output.inner_rect.height()).max(0.0);
    let mut state = output.state;
    let next_offset = (state.unclamped_offset().y + delta).clamp(0.0, max_offset);
    if (next_offset - state.unclamped_offset().y).abs() <= f32::EPSILON {
        return;
    }
    state.set_offset(Vec2::new(state.unclamped_offset().x, next_offset));
    state.store(ctx, output.id);
    ctx.request_repaint();
}

fn assistant_selection_autoscroll_delta(pointer: Pos2, viewport: Rect, stable_dt: f32) -> f32 {
    if pointer.x < viewport.left() || pointer.x > viewport.right() {
        return 0.0;
    }
    let (direction, distance) = if pointer.y < viewport.top() + ASSISTANT_SELECTION_SCROLL_EDGE {
        (
            -1.0,
            viewport.top() + ASSISTANT_SELECTION_SCROLL_EDGE - pointer.y,
        )
    } else if pointer.y > viewport.bottom() - ASSISTANT_SELECTION_SCROLL_EDGE {
        (
            1.0,
            pointer.y - (viewport.bottom() - ASSISTANT_SELECTION_SCROLL_EDGE),
        )
    } else {
        return 0.0;
    };
    let strength = (distance / ASSISTANT_SELECTION_SCROLL_EDGE).clamp(0.0, 1.0);
    let speed = ASSISTANT_SELECTION_SCROLL_MIN_SPEED
        + (ASSISTANT_SELECTION_SCROLL_MAX_SPEED - ASSISTANT_SELECTION_SCROLL_MIN_SPEED)
            * strength
            * strength;
    direction * speed * stable_dt.min(0.05)
}

fn chat_message_card(
    ui: &mut egui::Ui,
    role: ChatRole,
    content: &str,
    language: crate::preferences::AppLanguage,
    markdown: &mut ChatMarkdownState,
    message_ordinal: usize,
    streaming: bool,
) -> Option<String> {
    let is_user = role == ChatRole::User;
    let width = ui.available_width();
    let mut clicked_citation = None;
    egui::Frame::new()
        .fill(if is_user {
            palette().accent_soft
        } else {
            Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::NONE)
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 9))
        .show(ui, |ui| {
            ui.set_min_width((width - 20.0).max(1.0));
            if is_user {
                ui.add(
                    egui::Label::new(
                        RichText::new(content)
                            .size(crate::ui::scaled_font_size(12.5))
                            .color(palette().text),
                    )
                    .wrap()
                    .selectable(true),
                );
            } else {
                clicked_citation = markdown.show(ui, content, language, message_ordinal, streaming);
            }
        });
    clicked_citation
}

impl SelectedImage {
    pub(super) fn color_image(&self) -> egui::ColorImage {
        egui::ColorImage::from_rgba_unmultiplied(
            self.size,
            &self.pixels[..self.size[0] * self.size[1] * 4],
        )
    }
    pub(super) fn matches(&self, image: &ReaderImage, scroll_mode: bool) -> bool {
        std::sync::Arc::ptr_eq(&self.pixels, &image.pixels)
            && self.position == image.position
            && self.scroll_mode == scroll_mode
            && self.formula == image.formula
            && self.bounds.min == Pos2::new(image.x, image.y)
            && self.bounds.size() == Vec2::new(image.display_width, image.display_height)
    }
    pub(super) fn from_reader_image(
        image: &ReaderImage,
        scroll_mode: bool,
    ) -> Result<Self, &'static str> {
        let (Ok(width), Ok(height)) = (usize::try_from(image.width), usize::try_from(image.height))
        else {
            return Err("Image dimensions exceed the clipboard limit");
        };
        let Some(byte_len) = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return Err("Image dimensions exceed the clipboard limit");
        };
        if width == 0 || height == 0 || image.pixels.len() < byte_len {
            return Err("Image data is incomplete and cannot be copied");
        }
        if image.display_width <= 0.0 || image.display_height <= 0.0 {
            return Err("Image has invalid display bounds");
        }

        Ok(Self {
            formula: image.formula.clone(),
            origin: image.origin.clone(),
            pixels: image.pixels.clone(),
            size: [width, height],
            position: image.position,
            bounds: Rect::from_min_size(
                Pos2::new(image.x, image.y),
                Vec2::new(image.display_width, image.display_height),
            ),
            scroll_mode,
        })
    }
}

fn consume_copy_shortcut(
    input: &mut egui::InputState,
    shortcuts: &crate::preferences::ShortcutBindings,
) -> bool {
    let native_ctrl = egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::C);
    let native_cmd = egui::KeyboardShortcut::new(egui::Modifiers::MAC_CMD, egui::Key::C);
    let has_native = shortcuts.contains(&native_ctrl) || shortcuts.contains(&native_cmd);
    (has_native && consume_copy_event(&mut input.events)) || shortcuts.consume(input)
}

fn focus_unit_copy_text(
    focus_body_active: bool,
    text_edit_focused: bool,
    current_unit_is_image: bool,
    current_text: Option<&str>,
) -> Option<&str> {
    if !focus_body_active || text_edit_focused || current_unit_is_image {
        return None;
    }
    current_text.map(str::trim).filter(|text| !text.is_empty())
}

fn consume_copy_event(events: &mut Vec<egui::Event>) -> bool {
    let Some(index) = events
        .iter()
        .position(|event| matches!(event, egui::Event::Copy))
    else {
        return false;
    };
    events.remove(index);
    true
}

fn formula_preview_image(rendered: rebook_layout::MathResult) -> Result<egui::ColorImage, String> {
    let padding = 12.0;
    let width = rendered.width + padding * 2.0;
    let height = rendered.ascent + rendered.descent + padding * 2.0;
    let svg = rendered.svg(padding);
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default())
        .map_err(|error| error.to_string())?;
    let scale = (4096.0 / width.max(height)).min(2.0);
    let mut pixels = resvg::tiny_skia::Pixmap::new(
        (width * scale).ceil().max(1.0) as u32,
        (height * scale).ceil().max(1.0) as u32,
    )
    .ok_or("Formula preview is too large")?;
    pixels.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [pixels.width() as usize, pixels.height() as usize],
        pixels.data(),
    ))
}

#[derive(Clone, Copy)]
struct ChatProgressDisclosure {
    open: bool,
    response_started: bool,
}

fn show_chat_progress(
    ui: &mut egui::Ui,
    key: (u64, usize),
    entries: &[String],
    busy: bool,
    answering: bool,
    thinking_seconds: u64,
    language: AppLanguage,
) {
    let id = ui.make_persistent_id(("chat-progress", key));
    let response_started = answering || !busy;
    let mut disclosure = ui
        .ctx()
        .data_mut(|data| data.get_temp::<ChatProgressDisclosure>(id))
        .unwrap_or(ChatProgressDisclosure {
            open: !response_started,
            response_started,
        });
    // Collapse once when the answer begins, including a manually opened list.
    // Later chunks and completion must preserve the user's subsequent toggles.
    if response_started && !disclosure.response_started {
        disclosure.open = false;
        disclosure.response_started = true;
    }
    let label = if busy && !answering {
        language.text("正在思考", "Thinking").to_owned()
    } else {
        match language.resolved() {
            AppLanguage::English => format!("Thought for {thinking_seconds}s"),
            _ => format!("已思考 {thinking_seconds} 秒"),
        }
    };
    let clicked = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let arrow = ui.add(
                icon(if disclosure.open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                })
                .size(15.0)
                .color(palette().muted),
            );
            let title = ui.add(
                egui::Label::new(RichText::new(label).color(palette().muted)).selectable(false),
            );
            ui.interact(
                arrow.rect.union(title.rect),
                id.with("toggle"),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        })
        .inner;
    if clicked {
        disclosure.open = !disclosure.open;
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, disclosure));
    if disclosure.open {
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for entry in entries
                .iter()
                .map(|entry| entry.trim())
                .filter(|entry| !entry.is_empty())
            {
                ui.add(
                    egui::Label::new(RichText::new(entry).color(palette().muted))
                        .wrap()
                        .selectable(true),
                );
            }
            if busy && !answering {
                ui.add(crate::ui::LoadingSpinner::new());
            }
        });
    }
}

fn color32(color: rebook_publication::Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(color.red, color.green, color.blue, color.alpha)
}

#[allow(clippy::cast_possible_truncation)]
fn unit_f32(value: f64) -> f32 {
    value.clamp(0.0, 1.0) as f32
}

pub(crate) fn paint_toolbar_title(
    ui: &egui::Ui,
    toolbar_rect: Rect,
    title_x: f32,
    title: &str,
    left_control_count: f32,
) {
    // The title follows the body center. Controls only constrain its available
    // width, so asymmetric native caption buttons cannot shift the title.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let right_controls_width = TOOLBAR_CONTROL_SIZE;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let right_controls_width = TOOLBAR_CONTROL_SIZE * 2.0 + 12.0;
    let title_clip = Rect::from_min_max(
        Pos2::new(
            toolbar_rect.left()
                + TOOLBAR_CONTROL_SIZE * left_control_count
                + f32::from(SIDEBAR_PADDING)
                + 8.0,
            toolbar_rect.top(),
        ),
        Pos2::new(
            toolbar_rect.right() - right_controls_width - 8.0,
            toolbar_rect.bottom(),
        ),
    );
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let title_clip = {
        let mut title_clip = title_clip;
        for rect in crate::app::window_chrome::geometry(ui.ctx()).excluded {
            if rect.intersects(toolbar_rect) {
                if rect.center().x < title_x {
                    title_clip.min.x = title_clip.min.x.max(rect.right() + 8.0);
                } else {
                    title_clip.max.x = title_clip.max.x.min(rect.left() - 8.0);
                }
            }
        }
        title_clip
    };
    let width = ((title_x - title_clip.left()).min(title_clip.right() - title_x) * 2.0).max(0.0);
    if width <= 0.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple(
        title.to_owned(),
        egui::FontId::proportional(crate::ui::interface_size(TOOLBAR_TITLE_SIZE)),
        palette().text,
        width,
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let left = title_x - galley.size().x * 0.5;
    ui.painter().with_clip_rect(title_clip).galley(
        Pos2::new(left, toolbar_rect.center().y - galley.size().y * 0.5),
        galley,
        palette().text,
    );
}

fn last_visible_selection_rect(
    rects: &[rebook_reader::ReaderSelectionRect],
    positions: &[rebook_reader::ReaderPosition],
) -> Option<rebook_reader::ReaderSelectionRect> {
    rects
        .iter()
        .rev()
        .find(|rect| positions.contains(&rect.position))
        .copied()
}

fn page_wheel_input_allowed(pointer_over_page: bool, blocked: bool) -> bool {
    pointer_over_page && !blocked
}

#[cfg(test)]
mod reference_suggestion_label_tests {
    use super::*;

    #[test]
    fn focus_assistant_popup_composer_stays_inside_allocated_height() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Focus;
        reader.ui.assistant_panel = Some(AssistantPanel::Chat);
        reader.ui.assistant_presentation = super::super::AssistantPresentation::Popup;
        let ctx = egui::Context::default();
        for width in [120.0_f32, 300.0, 420.0] {
            for has_conversation in [false, true] {
                for count in [0, 1, 8, 1, 0] {
                    reader.chat.pending_images = (1..=count)
                        .map(|ordinal| {
                            crate::plugins::chat_media::PendingChatImage::from_clipboard(
                                ordinal,
                                320,
                                180,
                                vec![7; 320 * 180 * 4],
                            )
                            .unwrap()
                        })
                        .collect();
                    let mut overflow = 0.0;
                    for frame in 0..3 {
                        let mut output = ctx.run_ui(Default::default(), |root| {
                            egui::CentralPanel::default().show(root, |ui| {
                                let height = if has_conversation {
                                    280.0_f32.max(reader.chat.popup_footer_height + 96.0)
                                } else {
                                    reader.chat.popup_footer_height.max(ASSISTANT_INPUT_HEIGHT)
                                };
                                ui.allocate_ui_with_layout(
                                    Vec2::new(width, height),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        let allotted_bottom = ui.max_rect().bottom();
                                        reader.focus_assistant_dialog(ui, has_conversation);
                                        overflow = ui.min_rect().bottom() - allotted_bottom;
                                    },
                                );
                            });
                        });
                        output.textures_delta.clear();
                        assert!(
                            overflow <= 0.5,
                            "width={width}, images={count}, history={has_conversation}, overflow={overflow}"
                        );
                        if frame == 2 {
                            assert_eq!(
                                output.platform_output.num_completed_passes, 1,
                                "settled footer must not keep requesting layout passes"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn focus_assistant_popup_shrinks_after_removing_an_attachment() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.ui.assistant_panel = Some(AssistantPanel::Chat);
        reader.ui.assistant_presentation = super::super::AssistantPresentation::Popup;
        let ctx = egui::Context::default();
        let page = Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 600.0));
        reader.chat.pending_images.push(
            crate::plugins::chat_media::PendingChatImage::from_clipboard(
                1,
                32,
                32,
                vec![255; 32 * 32 * 4],
            )
            .unwrap(),
        );
        let draw = |reader: &mut DesktopReader| {
            let mut passes = 0;
            for _ in 0..3 {
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                        ..Default::default()
                    },
                    |_| reader.focus_assistant_overlay(&ctx, page),
                );
                passes = output.platform_output.num_completed_passes;
                output.drop_without_applying_deltas();
            }
            assert_eq!(passes, 1, "the popup should settle after reflow");
            ctx.memory(|mem| mem.area_rect(egui::Id::unique("focus-assistant")))
                .expect("focus assistant popup is visible")
        };

        let expanded = draw(&mut reader);
        reader.chat.pending_images.clear();
        let collapsed = draw(&mut reader);
        let insets = focus_assistant_frame(egui::Margin::symmetric(10, 6)).total_margin();
        assert!(expanded.height() > collapsed.height());
        assert!((collapsed.height() - ASSISTANT_INPUT_HEIGHT - insets.sum().y).abs() < 0.5);
        assert!((collapsed.center().y - page.center().y).abs() < 0.5);
    }

    #[test]
    fn chat_progress_expands_to_content_with_compact_rows() {
        let ctx = egui::Context::default();
        let mut entries: Vec<_> = (0..12).map(|i| format!("Tool call {i}\n\n")).collect();
        entries[5] = "Tool call 5: a longer search query that wraps onto multiple lines".into();
        entries.insert(4, "\n\n".into());
        let mut height = 0.0;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 800.0))),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let top = ui.cursor().top();
                    show_chat_progress(ui, (1, 0), &entries, true, false, 0, AppLanguage::English);
                    height = ui.cursor().top() - top;
                });
            },
        );
        output.textures_delta.clear();
        let rows: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().starts_with("Tool call ") => {
                    Some(Rect::from_min_size(text.pos, text.galley.size()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            rows.len(),
            12,
            "all tool rows must be visible without nested scrolling"
        );
        for pair in rows.windows(2) {
            let gap = pair[1].top() - pair[0].bottom();
            assert!((0.0..=3.0).contains(&gap), "tool row gap is {gap}");
        }
        assert!(
            rows[5].height() > rows[0].height(),
            "long queries must wrap"
        );
        assert!(
            height > 180.0,
            "tool list must grow beyond the old scroll limit: {height}"
        );
        assert!(height >= rows.last().unwrap().bottom() - rows[0].top());
    }

    #[test]
    fn chat_progress_collapses_once_when_answer_starts_and_can_be_reopened() {
        let ctx = egui::Context::default();
        let entries = vec!["Tool call 0".to_owned()];
        let mut header = Rect::NOTHING;
        let mut render = |busy, answering, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        show_chat_progress(
                            ui,
                            (1, 0),
                            &entries,
                            busy,
                            answering,
                            49,
                            AppLanguage::English,
                        );
                    });
                },
            );
            output.textures_delta.clear();
            let mut tool_visible = false;
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    if text.galley.text() == "Tool call 0" {
                        tool_visible = true;
                    }
                    if text.galley.text() == "Thinking"
                        || text.galley.text().starts_with("Thought for")
                    {
                        header = Rect::from_min_size(text.pos, text.galley.size());
                    }
                }
            }
            (tool_visible, header.center())
        };
        let (visible, pos) = render(true, false, vec![]);
        assert!(visible);
        // Close and reopen during thinking so a manual expansion cannot mask
        // the transition to answering.
        for expected_open in [false, true] {
            render(
                true,
                false,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            assert_eq!(
                render(
                    true,
                    false,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                )
                .0,
                expected_open
            );
        }
        let (visible, pos) = render(true, true, vec![]);
        assert!(!visible, "answering must collapse the tool list");
        // Click the real disclosure header while the answer is still streaming.
        render(
            true,
            true,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(
            render(
                true,
                true,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE
                },]
            )
            .0
        );
        assert!(
            render(true, true, vec![]).0,
            "later answer chunks must preserve manual expansion"
        );
        assert!(
            render(false, true, vec![]).0,
            "completion must preserve manual expansion"
        );
    }

    #[test]
    fn idle_classic_footnote_hover_keeps_scroll_and_stops_repainting() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let ctx = egui::Context::default();
        let footnotes = vec![super::super::FocusFootnote {
            stable_id: None,
            owner: None,
            number: 1,
            citation: None,
            text: "A footnote".into(),
        }];
        for pass in 0..8 {
            if pass == 1 {
                reader.ui.focus_footnote_scroll_delta = 77.0;
            }
            let anchor_y = if pass < 7 { 120.0 } else { 140.0 };
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(f64::from(pass) * 0.1),
                    ..Default::default()
                },
                |_| reader.show_classic_hover_footnotes(&ctx, footnotes.clone(), None, anchor_y),
            );
            let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            output.textures_delta.clear();
            if pass == 6 {
                assert_eq!(delay, Duration::MAX);
                assert_eq!(reader.ui.focus_footnote_scroll_delta, 77.0);
            } else if pass == 7 {
                assert_eq!(delay, Duration::ZERO);
                assert_eq!(reader.ui.focus_footnote_scroll_delta, 0.0);
            }
        }
    }

    #[test]
    fn chat_keyboard_scroll_reaches_conversation_with_expanded_tools() {
        for focus in [false, true] {
            for expanded in [false, true] {
                let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
                reader.reading_mode = if focus {
                    crate::preferences::ReadingMode::Focus
                } else {
                    crate::preferences::ReadingMode::Classic
                };
                reader.ui.assistant_panel = Some(AssistantPanel::Chat);
                reader.chat.messages.push(crate::plugins::ChatTurn {
                    thinking_seconds: None,
                    progress: Vec::new(),
                    images: Vec::new(),
                    role: ChatRole::Assistant,
                    content: "A long answer paragraph.\n\n".repeat(40),
                    display_content: None,
                });
                reader.chat.streaming = Some(super::super::ChatStreamingState {
                    thinking_seconds: None,
                    started: Instant::now(),
                    task_id: 1,
                    content: String::new(),
                    progress: (0..30)
                        .map(|i| format!("Tool call {i}: searchBook"))
                        .collect(),
                    reasoning_index: None,
                    tools: Default::default(),
                });
                let ctx = egui::Context::default();
                ctx.all_styles_mut(|style| {
                    style.scroll_animation = egui::style::ScrollAnimation::none()
                });
                let mut offsets = Vec::new();
                for frame in 0..6 {
                    let key = match frame {
                        2 => Some(egui::Key::ArrowUp),
                        4 => Some(egui::Key::ArrowDown),
                        _ => None,
                    };
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                Vec2::new(500.0, 400.0),
                            )),
                            time: Some(frame as f64),
                            events: key
                                .into_iter()
                                .map(|key| egui::Event::Key {
                                    key,
                                    physical_key: None,
                                    pressed: true,
                                    repeat: false,
                                    modifiers: egui::Modifiers::NONE,
                                })
                                .collect(),
                            ..Default::default()
                        },
                        |root| {
                            if focus {
                                reader.keyboard_shortcuts(&ctx, false);
                            }
                            egui::CentralPanel::default().show(root, |ui| {
                                let id = ui.make_persistent_id(egui::IdSalt::new("scroll_area"));
                                reader.assistant_conversation(ui, 200.0, expanded);
                                offsets.push(
                                    egui::scroll_area::State::load(&ctx, id).unwrap().unclamped_offset().y,
                                );
                            });
                        },
                    );
                    output.textures_delta.clear();
                }
                assert!(offsets[1] > ASSISTANT_KEYBOARD_SCROLL_STEP);
                assert!(
                    (offsets[3] - (offsets[1] - ASSISTANT_KEYBOARD_SCROLL_STEP)).abs() < 1.0,
                    "Up did not scroll conversation: focus={focus}, expanded={expanded}, {offsets:?}"
                );
                assert!(
                    (offsets[5] - offsets[1]).abs() < 1.0,
                    "Down did not scroll conversation: focus={focus}, expanded={expanded}, {offsets:?}"
                );
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn opening_sidebar_header_and_toc_match_loaded_reader_with_and_without_cover_texture() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;
        for width in [220.0, 310.0, 420.0] {
            for title in ["Designing Type", "Thinking in Systems: A Primer (2008)"] {
                let classic = chrome::SidebarState {
                    width,
                    ..Default::default()
                };
                let width = classic.constrained(1200.0).width;
                let toc = vec![rebook_publication::TocEntry {
                    label: "Parent chapter".into(), href: None,
                    children: vec![rebook_publication::TocEntry {
                        label: "A long nested chapter label which is truncated in a narrow directory".into(),
                        href: Some(rebook_publication::PublicationUrl::parse("chapter.xhtml").unwrap()), children: vec![],
                    }],
                }, rebook_publication::TocEntry { label: "Leaf chapter".into(), href: None, children: vec![] }];
                let (mut reader, _, _) =
                    crate::reader::semantic_layout::tests::fixture_with_toc(toc.clone());
                let book = crate::library::LibraryBook {
                    id: "sidebar-audit".into(),
                    title: title.into(),
                    authors: vec!["Karen Cheng".into()],
                    file_name: "book.epub".into(),
                    path: "book.epub".into(),
                    cover_path: None,
                    added_at: 0,
                    cached_toc: Some(toc.into()),
                };
                let mut opening = crate::shelf::OpeningShell::new(
                    book.clone(),
                    Instant::now(),
                    ReadingMode::Classic,
                    classic,
                );
                opening.expand_toc_path(&[0]);
                opening.sidebar = opening.sidebar.constrained(1200.0);
                reader.reading_mode = ReadingMode::Classic;
                reader.display_metadata = crate::reader::BookDisplayMetadata::from(&book);
                reader.format = rebook_formats::BookFormat::Epub;
                reader.adopt_opening_chrome(ReadingMode::Classic, classic, classic);
                let parent = reader.reader.toc_items()[0].id.clone();
                reader.ui.expanded_toc.insert(parent);
                let ctx = egui::Context::default();
                let mut covers = crate::shelf::covers::CoverCache::default();
                let mut positions = Vec::new();
                for stage in 0..3 {
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                Vec2::new(1200.0, 800.0),
                            )),
                            ..Default::default()
                        },
                        |root| {
                            window_chrome::begin_frame(root.ctx());
                            if stage == 0 {
                                opening.ui(
                                    root,
                                    &mut covers,
                                    AppLanguage::English,
                                    &Default::default(),
                                    false,
                                );
                            } else {
                                if stage == 2 {
                                    reader.cover_texture = Some(ctx.load_texture(
                                        "sidebar-audit-cover",
                                        egui::ColorImage::filled([2, 2], Color32::WHITE),
                                        Default::default(),
                                    ));
                                }
                                reader.ui(root, None, false);
                            }
                        },
                    );
                    output.textures_delta.clear();
                    let text_rect = |label: &str| {
                        output
                            .shapes
                            .iter()
                            .find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text)
                                    if text.galley.text() == label
                                        && shape.clip_rect.right() <= width =>
                                {
                                    Some(Rect::from_min_size(text.pos, text.galley.size()))
                                }
                                _ => None,
                            })
                            .unwrap_or_else(|| panic!("sidebar label {label:?} is missing, stage={stage}, width={width}"))
                    };
                    let title_rect = text_rect(title);
                    let author_rect = text_rect("Karen Cheng");
                    let mut controls: Vec<_> = window_chrome::geometry(&ctx)
                        .excluded
                        .into_iter()
                        .filter(|rect| rect.right() <= width && rect.center().y < TOOLBAR_HEIGHT)
                        .collect();
                    controls.sort_by(|a, b| a.left().total_cmp(&b.left()));
                    assert_eq!(
                        controls.len(),
                        4,
                        "all directory tools paint from stage={stage}"
                    );
                    let toc_labels: Vec<_> = output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text)
                                if shape.clip_rect.right() <= width
                                    && ["Parent chapter", "A long ", "Leaf chapter"]
                                        .iter()
                                        .any(|label| text.galley.text().starts_with(label)) =>
                            {
                                Some((
                                    text.galley.text().to_owned(),
                                    Rect::from_min_size(text.pos, text.galley.size()),
                                ))
                            }
                            _ => None,
                        })
                        .collect();
                    assert_eq!(
                        toc_labels.len(),
                        3,
                        "parent, nested and leaf directory rows are visible, stage={stage}"
                    );
                    positions.push((title_rect, author_rect, controls, toc_labels));
                    output.textures_delta.clear();
                }
                assert_eq!(
                    positions[0], positions[1],
                    "loading and loaded directory geometry must match, width={width} title={title}"
                );
                assert_eq!(
                    positions[1], positions[2],
                    "cover decoding must not move book metadata or directory tools"
                );
            }
        }
    }

    /// A chip is a thumbnail and the cross that removes it, and the wrapped row
    /// places a chip by the size it asks for. A chip that asks for nothing is
    /// never wrapped, so the thumbnails used to run past the composer's edge and
    /// the cross could end up alone on the next row.
    #[test]
    fn pasted_image_chips_wrap_inside_the_composer() {
        let ctx = egui::Context::default();
        let mut pending: Vec<crate::plugins::chat_media::PendingChatImage> = (1..=8)
            .map(|ordinal| {
                crate::plugins::chat_media::PendingChatImage::from_clipboard(
                    ordinal,
                    320,
                    180,
                    vec![7; 320 * 180 * 4],
                )
                .expect("a 320x180 image is a valid attachment")
            })
            .collect();
        let mut widths = Vec::new();
        for width in [120.0, 300.0, 420.0] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        let over = ui
                            .allocate_ui_with_layout(
                                Vec2::new(width, 200.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    chat_pending_image_chips(
                                        ui,
                                        &mut pending,
                                        crate::preferences::AppLanguage::SimplifiedChinese,
                                    );
                                    ui.min_rect().right() - ui.max_rect().right()
                                },
                            )
                            .inner;
                        widths.push((width, over));
                    });
                },
            );
            output.textures_delta.clear();
        }
        for (width, over) in widths {
            assert!(over <= 0.5, "chips ran {over} past a {width}-wide composer");
        }
    }

    /// A pasted image adds a row to the composer, and the transcript above it
    /// has to be told how tall the composer became. Counting those rows from a
    /// constant left the composer floating above the bottom of the panel, and
    /// once a row cost more than the constant said, the input row was pushed
    /// out of the window. The composer now takes its height from the panel's
    /// bottom, so adding a row moves the transcript, never the input row.
    #[test]
    fn pasted_images_leave_the_composer_against_the_bottom_of_the_panel() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.ui.assistant_panel = Some(AssistantPanel::Chat);
        let panel = Vec2::new(422.0, 517.0);
        let ctx = egui::Context::default();
        let mut margins = Vec::new();
        for images in [0_usize, 5, 6, 8] {
            reader.chat.pending_images.clear();
            for ordinal in 1..=images {
                reader.chat.pending_images.push(
                    crate::plugins::chat_media::PendingChatImage::from_clipboard(
                        ordinal,
                        320,
                        180,
                        vec![7; 320 * 180 * 4],
                    )
                    .expect("a 320x180 image is a valid attachment"),
                );
            }
            for frame in 0..3 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            Vec2::new(1280.0, 760.0),
                        )),
                        time: Some(frame as f64),
                        ..Default::default()
                    },
                    |root| {
                        egui::CentralPanel::default().show(root, |ui| {
                            let gap = ui
                                .allocate_ui_with_layout(
                                    panel,
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        let allotted_bottom = ui.max_rect().bottom();
                                        reader.assistant(ui);
                                        allotted_bottom - ui.min_rect().bottom()
                                    },
                                )
                                .inner;
                            if frame > 0 {
                                margins.push((images, gap));
                            }
                        });
                    },
                );
                output.textures_delta.clear();
            }
        }
        let first = margins.first().expect("the panel was laid out").1;
        for (images, gap) in &margins {
            assert!(
                (gap - first).abs() < 1.0,
                "the composer moved when the pending images changed: {margins:?}"
            );
            assert!(
                *gap >= 0.0,
                "{images} pending images pushed the composer out of the panel: {margins:?}"
            );
        }
    }

    /// Turning to another paragraph while the docked panel stays open has to
    /// carry that paragraph into the conversation, exactly as opening the panel
    /// on it would; the paragraph left behind keeps its own reference, and a
    /// closed panel leaves the context alone.
    #[cfg(target_os = "windows")]
    #[test]
    fn opening_toolbar_icons_are_dim_from_first_frame_and_opaque_when_ready() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;
        use rebook_formats::BookFormat;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        for (mode, format) in [
            (ReadingMode::Classic, BookFormat::Epub),
            (ReadingMode::Focus, BookFormat::Epub),
            (ReadingMode::Classic, BookFormat::Pdf),
        ] {
            let sidebar = chrome::SidebarState::default().for_mode(mode);
            let book = crate::library::LibraryBook {
                id: "loading-icon-audit".into(),
                title: "Current chapter".into(),
                authors: vec![],
                file_name: format!("book.{}", format.storage_extension()),
                path: "book".into(),
                cover_path: None,
                added_at: 0,
                cached_toc: None,
            };
            let mut opening =
                crate::shelf::OpeningShell::new(book.clone(), Instant::now(), mode, sidebar);
            opening.pdf_toolbar.available = true;
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            reader.display_metadata = crate::reader::BookDisplayMetadata::from(&book);
            reader.format = format;
            reader.pdf_ocr.available = true;
            reader.adopt_opening_chrome(mode, sidebar, sidebar);
            let ctx = egui::Context::default();
            crate::ui::configure(
                &ctx,
                &Default::default(),
                rebook_layout::default_monospace_font(),
                AppLanguage::English,
                runtime.handle(),
            );
            let mut covers = crate::shelf::covers::CoverCache::default();
            let mut loading_icons = Vec::new();
            for stage in 0..4 {
                if stage == 3 {
                    // Production clears this only after the first successful
                    // GPU presentation, not merely after parsing finishes.
                    reader.mark_open_presented(&ctx);
                }
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            Vec2::new(1200.0, 800.0),
                        )),
                        ..Default::default()
                    },
                    |root| {
                        window_chrome::begin_frame(root.ctx());
                        if stage < 2 {
                            opening.ui(
                                root,
                                &mut covers,
                                AppLanguage::English,
                                &Default::default(),
                                false,
                            );
                        } else {
                            reader.ui(root, None, false);
                        }
                    },
                );
                output.textures_delta.clear();
                let mut icons: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|shape| {
                        let egui::Shape::Rect(rect) = &shape.shape else {
                            return None;
                        };
                        rect.brush.as_ref()?;
                        let center = rect.rect.center();
                        if (center.y - 22.0).abs() > 1.0 {
                            return None;
                        }
                        Some((center.x, rect.fill.a()))
                    })
                    .collect();
                icons.sort_by(|left, right| left.0.total_cmp(&right.0));
                if stage < 2 {
                    assert!(
                        icons.len() >= if mode == ReadingMode::Classic { 9 } else { 5 },
                        "toolbar and sidebar icons must paint on the first loading frame: {icons:?}"
                    );
                    assert!(
                        icons.iter().all(|(_, alpha)| (126..=129).contains(alpha)),
                        "all loading icons share one half-opacity fade, stage={stage}: {icons:?}"
                    );
                    if stage == 0 {
                        loading_icons = icons;
                    } else {
                        assert_eq!(
                            loading_icons, icons,
                            "loading opacity must not change on the next frame"
                        );
                    }
                } else if stage == 2 {
                    assert!(!icons.is_empty());
                    assert!(
                        icons.iter().all(|(_, alpha)| (126..=129).contains(alpha)),
                        "prepared reader must stay dim until its body is presented: {icons:?}"
                    );
                } else if stage == 3 {
                    for (center, _) in &loading_icons {
                        assert!(
                            icons
                                .iter()
                                .any(|(x, alpha)| (x - center).abs() < 1.0 && *alpha == 255),
                            "ready icon must restore full opacity at x={center}, mode={mode:?}, format={format:?}: {icons:?}"
                        );
                    }
                }
                output.textures_delta.clear();
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn pdf_header_buttons_keep_their_slots_from_opening_through_loaded_source_states() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;
        use crate::ui::TOOLBAR_STEP;
        use rebook_formats::BookFormat;
        for format in [
            BookFormat::Pdf,
            BookFormat::Epub,
            BookFormat::Mobi,
            BookFormat::Azw,
            BookFormat::Azw3,
            BookFormat::Fb2,
            BookFormat::Fbz,
            BookFormat::Cbz,
            BookFormat::Chm,
        ] {
            for (available, mode) in [
                (false, PdfOcrViewMode::Original),
                (true, PdfOcrViewMode::Original),
                (true, PdfOcrViewMode::Reflow),
            ] {
                let sidebar = chrome::SidebarState::default();
                let book = crate::library::LibraryBook {
                    id: "pdf-header-audit".into(),
                    title: "Current chapter".into(),
                    authors: vec![],
                    file_name: format!("book.{}", format.storage_extension()),
                    path: "book".into(),
                    cover_path: None,
                    added_at: 0,
                    cached_toc: None,
                };
                let mut opening = crate::shelf::OpeningShell::new(
                    book.clone(),
                    Instant::now(),
                    ReadingMode::Classic,
                    sidebar,
                );
                opening.header_title = Some(book.title.clone());
                opening.pdf_toolbar = chrome::PdfToolbarState { available, mode };
                let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
                reader.reading_mode = ReadingMode::Classic;
                reader.display_metadata = crate::reader::BookDisplayMetadata::from(&book);
                reader.format = format;
                reader.pdf_ocr.available = available;
                reader.pdf_ocr.mode = mode;
                reader.adopt_opening_chrome(ReadingMode::Classic, sidebar, sidebar);
                let ctx = egui::Context::default();
                let mut covers = crate::shelf::covers::CoverCache::default();
                for stage in 0..3 {
                    if stage == 2 {
                        reader.mark_open_presented(&ctx);
                    }
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                Vec2::new(1200.0, 800.0),
                            )),
                            ..Default::default()
                        },
                        |root| {
                            window_chrome::begin_frame(root.ctx());
                            if stage == 0 {
                                opening.ui(
                                    root,
                                    &mut covers,
                                    AppLanguage::English,
                                    &Default::default(),
                                    false,
                                );
                            } else {
                                reader.ui(root, None, false);
                            }
                        },
                    );
                    output.textures_delta.clear();
                    // Count back from the menu through sidebar, font, selection and translation.
                    let menu_center = 1200.0 - window_chrome::reserve_width(&ctx)
                        - 12.0 - TOOLBAR_CONTROL_SIZE * 0.5;
                    let switch_center = menu_center - 5.0 * TOOLBAR_STEP;
                    for center in [switch_center - TOOLBAR_STEP, switch_center] {
                        let present = window_chrome::geometry(&ctx).excluded.iter().any(|rect| {
                            rect.size() == Vec2::splat(32.0)
                                && (rect.center().x - center).abs() < 1.0
                                && (rect.center().y - 22.0).abs() < 1.0
                        });
                        assert_eq!(
                            present,
                            format == BookFormat::Pdf,
                            "PDF-only control at x={center}, stage={stage} format={format:?} available={available}"
                        );
                    }
                    if format == BookFormat::Pdf && stage != 1 {
                        let selected = output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                            if rect.corner_radius.nw > 0 && rect.rect.width() <= 32.0
                                && rect.rect.height() <= 32.0 && rect.rect.contains(Pos2::new(switch_center, 22.0))));
                        assert_eq!(
                            selected,
                            mode == PdfOcrViewMode::Reflow,
                            "the PDF mode indicator follows the resolved source, stage={stage}, available={available}"
                        );
                    }
                    output.textures_delta.clear();
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn reader_header_hover_is_suppressed_until_the_backdrop_is_gone() {
        use crate::app::window_chrome;
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let ctx = egui::Context::default();
        window_chrome::set_state(
            &ctx,
            window_chrome::WindowState {
                header_hovered: true,
                ..Default::default()
            },
        );
        for (blocked, menu_fading, previous_modal, target) in [
            (true, false, false, 0.0),
            (false, true, false, 0.0),
            (false, false, true, 0.0),
            (false, false, false, 1.0),
        ] {
            reader.ui.menu_motion = super::super::Motion::settled(if menu_fading { 0.5 } else { 0.0 });
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                ..Default::default()
            };
            if previous_modal {
                let mut output = ctx.run_ui(raw.clone(), |_| {
                    crate::ui::modal(&ctx, egui::Id::unique("closing-settings"), 0.2)
                        .show(&ctx, |ui| ui.label("Settings"));
                });
                output.textures_delta.clear();
            }
            let mut output = ctx.run_ui(raw, |root| {
                window_chrome::begin_frame(&ctx);
                reader.ui(root, None, blocked);
            });
            output.textures_delta.clear();
            assert_eq!(reader.ui.toolbar_motion.target, target);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn window_header_spans_pinned_panels_and_native_hover_reveals_reader_actions() {
        use crate::app::window_chrome;
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Classic;
        reader.ui.sidebar_pinned = true;
        reader.ui.sidebar_open = true;
        reader.ui.sidebar_motion.value = 1.0;
        reader.ui.sidebar_motion.target = 1.0;
        reader.ui.toolbar_motion.value = 0.0;
        reader.ui.toolbar_motion.target = 0.0;
        let ctx = egui::Context::default();
        window_chrome::set_state(
            &ctx,
            window_chrome::WindowState {
                header_hovered: true,
                ..Default::default()
            },
        );
        for _ in 0..2 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                    ..Default::default()
                },
                |root| {
                    window_chrome::begin_frame(&ctx);
                    reader.ui.last_motion_tick = Some(Instant::now() - Duration::from_millis(100));
                    let plan = reader.ui(root, None, false);
                    assert!(
                        plan.rect.left() > 200.0,
                        "pinned sidebar still consumes page width"
                    );
                    assert!(
                        (plan.rect.top() - (TOOLBAR_HEIGHT - HEADER_EDGE_FADE_HEIGHT)).abs() < 0.1,
                        "only the header’s internal fade overlaps the reading canvas"
                    );
                    window_chrome::paint_controls(&ctx);
                },
            );
            output.textures_delta.clear();
        }
        let geometry = window_chrome::geometry(&ctx);
        assert_eq!(geometry.header.unwrap().width(), 1200.0);
        assert_eq!(geometry.header.unwrap().height(), TOOLBAR_HEIGHT);
        assert_eq!(reader.ui.toolbar_motion.target, 1.0);
        let first_button = geometry.buttons[0].unwrap();
        assert!(
            geometry
                .excluded
                .iter()
                .filter(|rect| rect.left() < first_button.left())
                .all(|rect| rect.right() <= first_button.left()),
            "reader actions must leave space for window controls"
        );
        window_chrome::set_state(
            &ctx,
            window_chrome::WindowState {
                header_hovered: false,
                ..Default::default()
            },
        );
        let mut output = ctx.run_ui(Default::default(), |root| {
            window_chrome::begin_frame(&ctx);
            reader.ui(root, None, false);
            window_chrome::paint_controls(&ctx);
        });
        output.textures_delta.clear();
        assert!(
            reader.ui.toolbar_hide_at.is_some(),
            "native caption leave retains delayed hiding"
        );
        assert!(
            window_chrome::geometry(&ctx)
                .buttons
                .iter()
                .all(Option::is_some)
        );
    }
    use rebook_layout::ReaderStyle;

    #[cfg(target_os = "windows")]
    #[test]
    fn window_controls_follow_reader_header_visibility_without_moving_the_canvas() {
        use crate::app::window_chrome;
        for mode in [crate::preferences::ReadingMode::Classic, crate::preferences::ReadingMode::Focus] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            let ctx = egui::Context::default();
            let mut canvas = None;
            for visibility in [1.0, 0.5, 0.0, 0.5, 1.0] {
                for pass in 0..2 {
                    reader.ui.toolbar_motion = super::super::Motion::settled(visibility);
                    reader.ui.toolbar_hide_at = None;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                        ..Default::default()
                    }, |root| {
                        window_chrome::begin_frame(&ctx);
                        let plan = reader.ui(root, None, false);
                        if let Some(before) = canvas { assert_eq!(plan.rect, before); }
                        canvas = Some(plan.rect);
                        window_chrome::paint_controls(&ctx);
                    });
                    output.textures_delta.clear();
                    if pass == 0 { continue; } // egui measures a new Area before painting it.
                    let geometry = window_chrome::geometry(&ctx);
                    if visibility == 0.0 {
                        assert!(geometry.buttons.iter().all(Option::is_none), "hidden controls must not retain native click targets");
                    } else {
                        assert!(geometry.buttons.iter().all(Option::is_some));
                        let rect = Rect::from_min_size(Pos2::new(1200.0 - window_chrome::CONTROLS_WIDTH, 0.0), Vec2::new(window_chrome::CONTROLS_WIDTH, TOOLBAR_HEIGHT));
                        let fill = output.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Rect(shape) if shape.rect == rect => Some(shape.fill),
                            _ => None,
                        }).expect("visible caption background");
                        if visibility == 1.0 { assert_eq!(fill.a(), 255); }
                        else { assert!(fill.a() > 0 && fill.a() < 255, "caption controls must fade with the header"); }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn reader_side_panels_do_not_reveal_hidden_window_controls() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;

        for (mode, pinned, chat) in [
            (ReadingMode::Focus, false, false),
            (ReadingMode::Classic, false, false),
            (ReadingMode::Classic, true, false),
            (ReadingMode::Classic, false, true),
        ] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            reader.ui.sidebar_pinned = pinned;
            if chat {
                reader.ui.assistant_panel = Some(AssistantPanel::Chat);
            }
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
            let caption = Rect::from_min_size(
                Pos2::new(screen.right() - window_chrome::CONTROLS_WIDTH, screen.top()),
                Vec2::new(window_chrome::CONTROLS_WIDTH, TOOLBAR_HEIGHT),
            );
            for (opening, progress) in [(true, 0.25), (true, 1.0), (false, 0.5), (false, 0.0)] {
                if chat {
                    reader.ui.assistant_motion = super::super::Motion::settled(progress);
                } else {
                    reader.ui.sidebar_open = opening;
                    reader.ui.sidebar_motion = super::super::Motion::settled(progress);
                }
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |root| {
                        window_chrome::begin_frame(&ctx);
                        reader.ui(root, None, false);
                        window_chrome::paint_controls(&ctx);
                    },
                );
                output.textures_delta.clear();
                let geometry = window_chrome::geometry(&ctx);
                assert_eq!(geometry.controls_visibility, Some(0.0), "{mode:?}, pinned={pinned}, chat={chat}, progress={progress}");
                assert!(geometry.buttons.iter().all(Option::is_none));
                assert!(!output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == caption)
                }));
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn reader_title_tracks_body_center_and_leaves_room_for_both_action_groups() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;
        for width in [1200.0, 2560.0] {
            for fullscreen in [false, true] {
                for (mode, sidebar, spread) in [
                    (ReadingMode::Focus, false, SpreadMode::Scroll),
                    (ReadingMode::Classic, false, SpreadMode::Single),
                    (ReadingMode::Classic, true, SpreadMode::Double),
                    (ReadingMode::Classic, true, SpreadMode::Scroll),
                ] {
                    for assistant in [false, true] {
                        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
                        reader.reading_mode = mode;
                        let mut style = reader.reader.style();
                        style.spread = spread;
                        reader.snapshot = reader.reader.set_style(style).unwrap();
                        reader.ui.sidebar_pinned = true;
                        reader.ui.sidebar_open = sidebar;
                        reader.ui.sidebar_motion.value = if sidebar { 1.0 } else { 0.0 };
                        reader.ui.sidebar_motion.target = reader.ui.sidebar_motion.value;
                        reader.ui.toolbar_motion.value = 1.0;
                        reader.ui.toolbar_motion.target = 1.0;
                        reader.ui.toolbar_hovered = true;
                        if assistant {
                            reader.ui.assistant_panel = Some(AssistantPanel::Chat);
                            reader.ui.assistant_motion.value = 1.0;
                            reader.ui.assistant_motion.target = 1.0;
                        }
                        let ctx = egui::Context::default();
                        window_chrome::set_state(
                            &ctx,
                            window_chrome::WindowState {
                                fullscreen,
                                header_hovered: true,
                                ..Default::default()
                            },
                        );
                        for frame in 0..2 {
                            let mut body = Rect::NOTHING;
                            let mut output = ctx.run_ui(
                                egui::RawInput {
                                    screen_rect: Some(Rect::from_min_size(
                                        Pos2::ZERO,
                                        Vec2::new(width, 800.0),
                                    )),
                                    ..Default::default()
                                },
                                |root| {
                                    window_chrome::begin_frame(&ctx);
                                    body = reader.ui(root, None, false).rect;
                                    window_chrome::paint_controls(&ctx);
                                },
                            );
                            output.textures_delta.clear();
                            let label = reader.current_chapter_title();
                            let text = output
                                .shapes
                                .iter()
                                .find_map(|shape| match &shape.shape {
                                    egui::Shape::Text(text)
                                        if text.pos.y < TOOLBAR_HEIGHT
                                            && text.galley.text() == label =>
                                    {
                                        Some(text)
                                    }
                                    _ => None,
                                })
                                .expect("reader header title is visible");
                            let center = text.pos.x + text.galley.size().x * 0.5;
                            assert!(
                                (center - body.center().x).abs() < 1.0,
                                "frame={frame} width={width} mode={mode:?} assistant={assistant}: title={center}, body={}",
                                body.center().x
                            );
                            if frame == 1 && !assistant {
                                let geometry = window_chrome::geometry(&ctx);
                                let menu = ctx
                                    .memory(|memory| {
                                        memory.area_rect(egui::Id::unique("reader-window-menu"))
                                    })
                                    .unwrap();
                                let right = ctx
                                    .memory(|memory| {
                                        memory
                                            .area_rect(egui::Id::unique("reader-right-sidebar-toggle"))
                                    })
                                    .unwrap();
                                assert!(
                                    (menu.left() - right.right() - crate::ui::TOOLBAR_GAP).abs() < 1.0,
                                    "menu {menu:?} and sidebar toggle {right:?} must use the toolbar gap"
                                );
                                let toggle = body.left() + f32::from(SIDEBAR_PADDING)
                                    + TOOLBAR_CONTROL_SIZE * 0.5;
                                for x in [toggle, toggle + crate::ui::TOOLBAR_STEP] {
                                    assert!(geometry.excluded.iter().any(|rect| {
                                        (rect.width() - 32.0).abs() < 1.0
                                            && (rect.center().x - x).abs() < 1.0
                                            && (rect.center().y - 22.0).abs() < 1.0
                                    }), "missing left control at x={x}, width={width}, mode={mode:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sidebar_header_icons_fade_on_reversal_and_respect_native_button_space() {
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        crate::ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            crate::preferences::AppLanguage::English,
            runtime.handle(),
        );
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let mut samples = Vec::new();
        for progress in [0.25_f32, 0.5, 0.75, 1.0, 0.75, 0.5, 0.25] {
            let mut alphas = Vec::new();
            for _ in 0..2 {
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |root| {
                    let rect = Rect::from_min_max(Pos2::new(-256.0 * (1.0 - progress), 0.0), Pos2::new(256.0 * progress, TOOLBAR_HEIGHT));
                    let mut sidebar = root.new_child(egui::UiBuilder::new().max_rect(rect));
                    sidebar.set_clip_rect(screen.intersect(rect));
                    chrome::sidebar_frame(true).show(&mut sidebar, |ui| {
                        chrome::sidebar_toolbar(ui, crate::preferences::AppLanguage::English, crate::preferences::ReadingMode::Classic, false, SidebarTab::Toc, &Default::default(), true, progress);
                    });
                });
                output.textures_delta.clear();
                alphas.clear();
                for shape in &output.shapes {
                    if let egui::Shape::Rect(icon) = &shape.shape {
                        if icon.brush.is_none() { continue; }
                        let visible = icon.rect.intersect(shape.clip_rect);
                        if visible.is_positive() {
                            #[cfg(target_os = "macos")]
                            assert!(visible.left() >= crate::app::window_chrome::left_edge(&ctx), "animated icon entered the native traffic-light area");
                            alphas.push(icon.fill.a());
                        }
                    }
                }
            }
            samples.push(alphas.into_iter().max().unwrap_or(0));
        }
        assert!(samples[1] > 0 && samples[1] < samples[2] && samples[2] < samples[3], "icons must fade instead of snapping: {samples:?}");
        assert_eq!(samples[0], samples[6]);
        assert_eq!(samples[1], samples[5]);
        assert_eq!(samples[2], samples[4]);
    }

    #[test]
    fn reader_header_controls_fade_during_sidebar_layout_changes() {
        use crate::preferences::ReadingMode;
        for (mode, pinned) in [(ReadingMode::Classic, true), (ReadingMode::Classic, false), (ReadingMode::Focus, false)] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            reader.ui.sidebar_pinned = pinned;
            reader.ui.toolbar_motion = super::super::Motion::settled(1.0);
            let ctx = egui::Context::default();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            crate::ui::configure(
                &ctx,
                &Default::default(),
                rebook_layout::default_monospace_font(),
                crate::preferences::AppLanguage::English,
                runtime.handle(),
            );
            let mut samples = Vec::new();
            for progress in [0.0_f32, 0.25, 0.5, 0.75, 1.0, 0.75, 0.5, 0.25, 0.0] {
                reader.ui.sidebar_motion = super::super::Motion::settled(progress);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))), ..Default::default() }, |root| {
                    reader.toolbar(root, false);
                });
                output.textures_delta.clear();
                // Only the left navigation group moves. Linux also paints a
                // stationary menu icon on the right under native decorations.
                let alpha = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(icon) if icon.brush.is_some() && icon.rect.center().x < 600.0 => {
                        Some(icon.fill.a())
                    }
                    _ => None,
                }).max().unwrap_or(0);
                samples.push(alpha);
            }
            assert!(samples[0] > samples[1] && samples[1] > samples[2], "moving controls must fade out: {mode:?}, {samples:?}");
            if mode == ReadingMode::Classic && pinned {
                assert!(samples[2] < samples[3] && samples[3] < samples[4], "pinned header must fade back in at its new position");
            } else {
                assert_eq!(samples[4], 0, "drawer must fully cover the previous header actions");
            }
            assert_eq!(&samples[..4], &samples[5..].iter().copied().rev().collect::<Vec<_>>()[..], "reversing the motion must preserve opacity");
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn dragging_a_divider_in_the_header_does_not_drag_the_window() {
        use crate::app::window_chrome;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let mut resized = None;
        for frame in 0..5 {
            let point = Pos2::new(if frame < 3 { 240.0 } else { 280.0 }, 20.0);
            let mut events = vec![egui::Event::PointerMoved(point)];
            if frame == 2 || frame == 4 {
                events.push(egui::Event::PointerButton { pos: point, button: egui::PointerButton::Primary, pressed: frame == 2, modifiers: egui::Modifiers::NONE });
            }
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |_| {
                window_chrome::begin_frame(&ctx);
                window_chrome::header(&ctx, Rect::from_min_size(screen.min, Vec2::new(screen.width(), TOOLBAR_HEIGHT)));
                resized = panel_resize_pointer(&ctx, "header-divider-test", 240.0, false).or(resized);
                window_chrome::paint_controls(&ctx);
            });
            output.textures_delta.clear();
            assert!(output.viewport_output.values().all(|viewport| viewport.commands.iter().all(|command| !matches!(command, egui::ViewportCommand::StartDrag))));
        }
        assert_eq!(resized, Some(280.0));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn side_panel_headers_and_dividers_cover_the_title_bar_in_both_modes() {
        use crate::app::window_chrome;
        use crate::preferences::ReadingMode;
        for (mode, pinned) in [(ReadingMode::Classic, true), (ReadingMode::Classic, false), (ReadingMode::Focus, false)] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            reader.ui.sidebar_pinned = pinned;
            reader.ui.sidebar_open = true;
            reader.ui.sidebar_motion = super::super::Motion::settled(1.0);
            reader.ui.toolbar_motion = super::super::Motion::settled(1.0);
            reader.ui.assistant_presentation = super::super::AssistantPresentation::Sidebar;
            reader.ui.assistant_panel = Some(AssistantPanel::Chat);
            reader.ui.assistant_motion = super::super::Motion::settled(1.0);
            let ctx = egui::Context::default();
            let mut panel_id = egui::Id::NULL;
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
            for frame in 0..3 {
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |root| {
                    panel_id = root.make_persistent_id("reader-assistant");
                    window_chrome::begin_frame(&ctx);
                    reader.ui(root, None, false);
                    window_chrome::paint_controls(&ctx);
                });
                output.textures_delta.clear();
                if frame == 0 { continue; }
                let panel = egui::containers::panel::PanelState::load(&ctx, panel_id).unwrap().outer_rect;
                let header = Rect::from_min_max(panel.min, Pos2::new(panel.right(), panel.top() + TOOLBAR_HEIGHT));
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                    if rect.rect.height() == TOOLBAR_HEIGHT
                        && rect.fill == color32(reader.reader.style().background)
                        && rect.rect.intersect(shape.clip_rect).contains_rect(header))),
                    "assistant header must paint through both frame padding strips: {mode:?}, pinned={pinned}");
                let left_header = Rect::from_min_max(screen.min, Pos2::new(reader.ui.sidebar_display_width, TOOLBAR_HEIGHT));
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect)
                    if rect.fill == palette().sidebar && rect.rect.intersect(shape.clip_rect).contains_rect(left_header))),
                    "left sidebar frame must cover its complete header: {mode:?}, pinned={pinned}");
                for edge in [reader.ui.sidebar_display_width, panel.left()] {
                    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::LineSegment { points, .. }
                        if (points[0].x - edge).abs() < 0.1 && points[0].y == screen.top() && points[1].y == screen.bottom()
                            && shape.clip_rect.contains(points[0]) && shape.clip_rect.contains(points[1]))),
                        "divider must span header and body: {mode:?}, pinned={pinned}, edge={edge}");
                }
                let exclusions = window_chrome::geometry(&ctx).excluded;
                assert!(exclusions.iter().any(|rect| rect.contains(Pos2::new(reader.ui.sidebar_display_width, 20.0))), "left divider must exclude native window dragging");
                if pinned {
                    assert!(exclusions.iter().any(|rect| rect.contains(Pos2::new(panel.left(), 20.0))), "right divider must exclude native window dragging");
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn three_column_headers_leave_caption_buttons_and_menu_clear() {
        use crate::app::window_chrome;
        for width in [720.0, 1200.0] {
            for fullscreen in [false, true] {
                for assistant in [false, true] {
                    let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
                    reader.reading_mode = crate::preferences::ReadingMode::Classic;
                    reader.ui.sidebar_pinned = true;
                    reader.ui.sidebar_open = true;
                    reader.ui.sidebar_motion.value = 1.0;
                    reader.ui.sidebar_motion.target = 1.0;
                    reader.ui.toolbar_motion.value = 1.0;
                    reader.ui.toolbar_motion.target = 1.0;
                    if assistant {
                        reader.ui.assistant_panel = Some(AssistantPanel::Chat);
                        reader.ui.assistant_motion.value = 1.0;
                        reader.ui.assistant_motion.target = 1.0;
                    }
                    let ctx = egui::Context::default();
                    let mut panel_id = egui::Id::NULL;
                    let mut body = Rect::NOTHING;
                    window_chrome::set_state(
                        &ctx,
                        window_chrome::WindowState {
                            fullscreen,
                            header_hovered: true,
                            ..Default::default()
                        },
                    );
                    for _ in 0..2 {
                        let mut output = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    Pos2::ZERO,
                                    Vec2::new(width, 800.0),
                                )),
                                ..Default::default()
                            },
                            |root| {
                                panel_id = root.make_persistent_id("reader-assistant");
                                window_chrome::begin_frame(&ctx);
                                let plan = reader.ui(root, None, false);
                                body = plan.rect;
                                assert!(plan.rect.left() > 100.0);
                                assert!((plan.rect.top() - (TOOLBAR_HEIGHT - HEADER_EDGE_FADE_HEIGHT)).abs() < 0.1);
                                window_chrome::paint_controls(&ctx);
                            },
                        );
                        output.textures_delta.clear();
                        if assistant {
                            let panel = egui::containers::panel::PanelState::load(
                                &ctx,
                                panel_id,
                            )
                            .unwrap()
                            .outer_rect;
                            assert!(output.shapes.iter().any(|shape| {
                                matches!(&shape.shape, egui::Shape::Rect(rect)
                                    if rect.rect.left() <= panel.left()
                                        && (rect.rect.right() - width).abs() < 0.01
                                        && rect.rect.top() == panel.top()
                                        && rect.rect.height() == TOOLBAR_HEIGHT
                                        && rect.fill == color32(reader.reader.style().background))
                            }), "assistant header matches the page and caption background");
                        }
                        output.textures_delta.clear();
                    }
                    let geometry = window_chrome::geometry(&ctx);
                    let caption_left = width - window_chrome::reserve_width(&ctx);
                    let menu = geometry
                        .excluded
                        .iter()
                        .find(|rect| {
                            (rect.width() - TOOLBAR_CONTROL_SIZE).abs() < 0.01
                                && (rect.right() - (caption_left - 12.0)).abs() < 0.01
                        })
                        .expect("menu stays immediately left of window controls");
                    assert!(menu.top() >= 0.0 && menu.bottom() <= TOOLBAR_HEIGHT);
                    assert!(
                        geometry
                            .excluded
                            .iter()
                            .filter(|rect| rect.left() < caption_left)
                            .all(|rect| rect.right() <= caption_left),
                        "page controls cannot overlap native caption controls"
                    );
                    let left_toggle = ctx
                        .memory(|memory| {
                            memory.area_rect(egui::Id::unique("reader-left-sidebar-toggle"))
                        })
                        .unwrap();
                    let right_toggle = ctx
                        .memory(|memory| {
                            memory.area_rect(egui::Id::unique("reader-right-sidebar-toggle"))
                        })
                        .unwrap();
                    assert!(
                        (left_toggle.left() - body.left() - f32::from(SIDEBAR_PADDING)).abs()
                            < 1.0,
                        "left toggle {left_toggle:?} stays outside the sidebar, body={body:?}"
                    );
                    assert!(
                        right_toggle.right() <= menu.left(),
                        "right toggle stays inside content header"
                    );
                    if assistant {
                        let assistant_left = egui::containers::panel::PanelState::load(
                            &ctx,
                            panel_id,
                        )
                        .unwrap()
                        .outer_rect
                        .left();
                        assert!(
                            right_toggle.right() <= assistant_left,
                            "right toggle stays outside the assistant column"
                        );
                        assert!(
                            !geometry
                                .excluded
                                .iter()
                                .any(|rect| rect.left() >= assistant_left
                                    && rect.right() <= menu.left()
                                    && rect.top() < TOOLBAR_HEIGHT),
                            "assistant actions belong below the header"
                        );
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn focus_sidebar_spans_caption_and_scrim_dims_window_controls() {
        use crate::app::window_chrome;
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Focus;
        reader.ui.sidebar_pinned = false;
        reader.ui.sidebar_open = true;
        reader.ui.toolbar_motion = super::super::Motion::settled(1.0);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        for fullscreen in [false, true] {
            window_chrome::set_state(
                &ctx,
                window_chrome::WindowState {
                    fullscreen,
                    ..Default::default()
                },
            );
            for progress in [0.25, 0.5, 1.0, 0.5, 0.25] {
                let mut painted = None;
                for _ in 0..2 {
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |_| {
                            window_chrome::begin_frame(&ctx);
                            window_chrome::header(
                                &ctx,
                                Rect::from_min_size(
                                    screen.min,
                                    Vec2::new(screen.width(), TOOLBAR_HEIGHT),
                                ),
                            );
                            reader.floating_sidebar(&ctx, progress);
                            reader.header_sidebar_toggles(
                                &ctx,
                                window_chrome::body_rect(&ctx),
                                progress,
                            );
                            window_chrome::paint_controls(&ctx);
                        },
                    );
                    output.textures_delta.clear();
                    painted = Some(output);
                }
                let output = painted.unwrap();
                let opacity = Color32::BLACK.gamma_multiply(0.31 * progress);
                let drawer = ctx
                    .memory(|memory| memory.area_rect(egui::Id::unique("reader-sidebar-floating")))
                    .unwrap();
                let scrim = ctx
                    .memory(|memory| memory.area_rect(egui::Id::unique("reader-sidebar-scrim")))
                    .unwrap();
                assert_eq!(drawer.top(), screen.top());
                assert!((drawer.bottom() - screen.bottom()).abs() < 0.01);
                assert!((drawer.left() + reader.ui.sidebar_width * (1.0 - progress)).abs() < 0.01);
                assert_eq!(scrim.top(), screen.top());
                assert_eq!(scrim.bottom(), screen.bottom());
                assert!((scrim.left() - drawer.right()).abs() < 0.01);
                assert_eq!(scrim.right(), screen.right());
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == scrim && rect.fill == opacity && shape.clip_rect.left() >= drawer.right() - 0.01)), "body tint stays outside the drawer throughout the animation");
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect.left() >= drawer.right() - 0.01 && rect.rect.top() == screen.top() && rect.rect.bottom() == TOOLBAR_HEIGHT && rect.fill == opacity)), "header tint aligns with the body tint");
                let toggle_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("reader-left-sidebar-toggle"));
                assert_eq!(ctx.memory(|memory| memory.areas().is_visible(&toggle_layer)), progress < 0.999,
                    "external expansion button fades during the transition and is hidden at the fully open endpoint");
                assert!(!window_chrome::geometry(&ctx).drag_enabled);
                assert!(
                    (window_chrome::geometry(&ctx).header_masks[0].1 - 0.31 * progress).abs()
                        < 0.001
                );
                assert!(
                    window_chrome::geometry(&ctx)
                        .excluded
                        .iter()
                        .filter(|rect| (rect.width() - TOOLBAR_CONTROL_SIZE).abs() < 0.01
                            && rect.left() < drawer.right())
                        .all(|rect| (rect.center().y - TOOLBAR_HEIGHT * 0.5).abs() < 0.01),
                    "drawer header buttons remain on the caption row"
                );
                assert!(
                    window_chrome::geometry(&ctx)
                        .buttons
                        .iter()
                        .all(Option::is_none),
                    "the dimmed caption has no native button targets"
                );
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn focus_sidebar_scrim_closes_on_an_outside_click() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Focus;
        reader.ui.sidebar_pinned = false;
        reader.ui.sidebar_open = true;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let outside = Pos2::new(900.0, 400.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: outside,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![],
            vec![egui::Event::PointerMoved(outside)],
            vec![button(true)],
            vec![button(false)],
        ] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |_| reader.floating_sidebar(&ctx, 1.0),
            );
            output.textures_delta.clear();
        }
        assert!(!reader.ui.sidebar_open);
    }

    #[test]
    fn reader_menu_has_only_settings_and_feedback() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.language = AppLanguage::English;
        reader.set_overlay(ReaderOverlay::Menu);
        reader.ui.menu_motion.value = 1.0;
        let ctx = egui::Context::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        crate::ui::configure(
            &ctx,
            &Default::default(),
            rebook_layout::default_monospace_font(),
            reader.language,
            runtime.handle(),
        );
        let mut render = || {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                    ..Default::default()
                },
                |_| reader.menu(&ctx),
            )
        };
        // The popup needs one sizing pass before it is painted.
        render().textures_delta.clear();
        let mut output = render();
        output.textures_delta.clear();
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Settings", "Report an issue"]);
    }

    #[test]
    fn reader_menu_backdrop_blocks_header_buttons_and_dismisses_menu() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.set_overlay(ReaderOverlay::Menu);
        reader.ui.menu_motion.value = 1.0;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let button_rect = Rect::from_min_size(Pos2::new(20.0, 8.0), Vec2::splat(32.0));
        let outside = button_rect.center();
        let click = |pressed| egui::Event::PointerButton {
            pos: outside,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![],
            vec![egui::Event::PointerMoved(outside)],
            vec![click(true)],
            vec![click(false)],
        ] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |_| {
                    let background = egui::Area::new(egui::Id::unique("covered-header-button"))
                        .order(egui::Order::Middle)
                        .default_size(button_rect.size())
                        .fixed_pos(button_rect.min)
                        .show(&ctx, |ui| {
                            ui.allocate_exact_size(button_rect.size(), egui::Sense::click()).1
                        });
                    assert!(!background.inner.hovered());
                    assert!(!background.inner.clicked());
                    reader.menu(&ctx);
                },
            );
            output.textures_delta.clear();
        }
        assert!(reader.ui.overlay != ReaderOverlay::Menu);
    }

    #[test]
    fn footnote_center_tracks_translated_and_split_body_geometry() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let page = Rect::from_min_size(egui::pos2(40.0, 30.0), egui::vec2(800.0, 600.0));
        let mut heights = Vec::new();
        for stage in 0..3 {
            if stage == 1 {
                reader.translation_source.set_enabled(true).unwrap();
                reader
                    .translation_source
                    .set_mode(crate::plugins::TranslationMode::Replace)
                    .unwrap();
                reader.translation_source.store_batch(0, &[crate::plugins::BlockTranslation { block_index: 0, segment_index: None, text: "Translated text changes paragraph height. A second sentence can be split.".into() }]).unwrap();
                reader.refresh_translation_view();
            } else if stage == 2 {
                reader.toggle_current_focus_structure();
            }
            let layout = reader.current_scroll_layout().unwrap();
            reader.rebuild_focus_units(&layout);
            reader.scroll_viewport = Some(super::super::ScrollViewportState {
                size: page.size(),
                offset_y: 80.0,
            });
            let unit = &reader.focus_units[reader.focus_unit_index];
            let (body, _) = super::super::focus_unit_geometry(&layout, &unit.paint_ranges).unwrap();
            heights.push(body.height());
            // Navigation may include a preceding heading, or have been cached
            // before a reflow. Neither should change the popup's body anchor.
            reader.focus_units[reader.focus_unit_index].rect.min.y -= 200.0;
            let expected =
                focus_unit_screen_center_y(body, 80.0, reader.scroll_content_padding(600.0), page);
            assert!(
                (reader.focused_footnote_screen_center_y(page).unwrap() - expected).abs() < 0.01
            );
        }
        assert!(heights[1] < heights[0], "{heights:?}");
        assert!(heights[2] != heights[0], "{heights:?}");
    }

    #[test]
    fn formula_preview_renders_latex_with_paper_and_padding() {
        let image = formula_preview_image(rebook_math::math::render_math(r"\frac{x^2}{y} = 1", 32.0, "#000000", true).unwrap()).unwrap();
        assert!(image.size[0] > 48 && image.size[1] > 48);
        assert!(image.pixels.iter().any(|pixel| pixel.r() < 128));
        assert!(image.pixels.iter().all(|pixel| pixel.a() == 255));
        assert!(
            image.pixels[..image.size[0]]
                .iter()
                .all(|pixel| *pixel == egui::Color32::WHITE)
        );
        assert!(
            image.pixels[image.pixels.len() - image.size[0]..]
                .iter()
                .all(|pixel| *pixel == egui::Color32::WHITE)
        );
    }

    #[test]
    fn image_preview_shortcuts_respect_typing_and_keep_zoom_in_the_modal() {
        for (typing, sidebar) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            let layout = reader.current_scroll_layout().unwrap();
            reader.rebuild_focus_units(&layout);
            let index = reader
                .focus_units
                .iter()
                .position(|unit| unit.is_image)
                .unwrap();
            reader.select_focus_unit(index);
            reader.ui.sidebar_open = sidebar;
            reader.ui.focus_footnotes_visible = true;
            let ctx = egui::Context::default();
            let mut draft = String::new();
            if typing {
                let mut output = ctx.run_ui(Default::default(), |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        ui.text_edit_singleline(&mut draft).request_focus();
                    });
                });
                output.textures_delta.clear();
                assert!(ctx.text_edit_focused());
            }
            let frame = |reader: &mut DesktopReader, key| {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                        events: vec![egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..Default::default()
                    },
                    |_| reader.keyboard_shortcuts(&ctx, false),
                );
                output.textures_delta.clear();
            };
            let finish_fade = |reader: &mut DesktopReader| {
                let now = ctx.input(|i| i.time);
                let mut output = ctx.run_ui(egui::RawInput { time: Some(now + 0.2), ..Default::default() }, |_| reader.image_preview_overlay(&ctx));
                output.textures_delta.clear();
            };
            frame(&mut reader, egui::Key::Num0);
            assert_eq!(reader.image_preview.is_some(), !typing);
            if typing {
                continue;
            }
            assert!(!reader.ui.focus_footnotes_visible);
            frame(&mut reader, egui::Key::Equals);
            assert!((reader.image_preview.as_ref().unwrap().zoom - 1.25).abs() < 0.001);
            frame(&mut reader, egui::Key::Minus);
            assert!((reader.image_preview.as_ref().unwrap().zoom - 1.0).abs() < 0.001);
            assert_eq!(reader.focus_unit_index, index);
            frame(&mut reader, egui::Key::Num0);
            finish_fade(&mut reader);
            assert!(reader.image_preview.is_none());
            frame(&mut reader, egui::Key::Num0);
            assert!(reader.image_preview.is_some());
            frame(&mut reader, egui::Key::Escape);
            finish_fade(&mut reader);
            assert!(reader.image_preview.is_none());
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn image_preview_backdrop_covers_header_and_caption_controls() {
        use crate::app::window_chrome;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        for fullscreen in [false, true] {
            window_chrome::set_state(
                &ctx,
                window_chrome::WindowState {
                    fullscreen,
                    ..Default::default()
                },
            );
            // The caption already exists when a real reader opens a preview.
            // Starting both Areas together hides their relative ordering bug.
            for frame in 0..7 {
                let preview_open = (2..5).contains(&frame);
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |_| {
                        window_chrome::begin_frame(&ctx);
                        window_chrome::header(
                            &ctx,
                            Rect::from_min_size(
                                screen.min,
                                Vec2::new(800.0, window_chrome::HEIGHT),
                            ),
                        );
                        if preview_open {
                            show_image_preview_area(
                                &ctx, egui::Id::unique("reader-image-preview"),
                                crate::ui::overlay_rect(&ctx),
                                Rect::from_min_size(
                                    Pos2::new(200.0, 150.0),
                                    Vec2::new(400.0, 300.0),
                                ),
                                TextureId::default(),
                                100.0,
                                1.0,
                                true,
                            );
                        }
                        window_chrome::paint_controls(&ctx);
                        assert_eq!(
                            window_chrome::geometry(&ctx).buttons[0].is_none(),
                            preview_open || fullscreen
                        );
                    },
                );
                output.textures_delta.clear();
                if !preview_open {
                    assert_eq!(window_chrome::geometry(&ctx).overlay_dim, 0.0);
                    continue;
                }
                if frame == 2 {
                    continue; // egui's first Area pass measures its size without painting.
                }
                let backdrop_index = output
                    .shapes
                    .iter()
                    .position(|shape| {
                        matches!(&shape.shape, egui::Shape::Rect(rect)
                        if rect.rect == screen
                        && rect.fill == Color32::from_black_alpha(190)
                        && shape.clip_rect.contains_rect(screen))
                    })
                    .expect("preview covers the full window");
                if !fullscreen {
                    let controls = Rect::from_min_size(
                        Pos2::new(screen.right() - window_chrome::CONTROLS_WIDTH, 0.0),
                        Vec2::new(window_chrome::CONTROLS_WIDTH, window_chrome::HEIGHT),
                    );
                    let bg = crate::ui::palette().background;
                    let dim = 190.0 / 255.0;
                    let dimmed_bg = Color32::from_rgba_unmultiplied(
                        ((bg.r() as f32) * (1.0 - dim)).round() as u8,
                        ((bg.g() as f32) * (1.0 - dim)).round() as u8,
                        ((bg.b() as f32) * (1.0 - dim)).round() as u8,
                        bg.a(),
                    );
                    let caption_index = output
                        .shapes
                        .iter()
                        .position(|shape| {
                            matches!(&shape.shape, egui::Shape::Rect(rect)
                            if rect.rect == controls
                            && rect.fill == dimmed_bg)
                        })
                        .expect("pre-dimmed caption background");
                    assert!(
                        backdrop_index < caption_index,
                        "pre-dimmed caption background must sit above the preview scrim without a second dim layer"
                    );
                }
            }
        }
    }

    #[test]
    fn image_preview_fades_pixels_and_releases_texture_without_idle_repaints() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let mut initial = ctx.run_ui(egui::RawInput { time: Some(0.0), screen_rect: Some(screen), ..Default::default() }, |_| {});
        initial.textures_delta.clear();
        reader.open_color_image_preview(&ctx, egui::ColorImage::filled([100, 100], Color32::WHITE), "fade-test");
        let texture = reader.image_preview.as_ref().unwrap().texture.id();
        let mut frame = |time, close| {
            let mut output = ctx.run_ui(egui::RawInput { time: Some(time), screen_rect: Some(screen), ..Default::default() }, |_| {
                if close { reader.close_image_preview(&ctx); }
                reader.image_preview_overlay(&ctx);
            });
            let freed = output.textures_delta.free.clone();
            output.textures_delta.clear();
            (output, freed)
        };
        frame(0.0, false);
        let alpha = |output: &egui::FullOutput| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture => Some(mesh.vertices[0].color.a()),
                _ => None,
            }).expect("preview image is painted")
        };
        let opening = frame(0.09, false).0;
        assert!((i32::from(alpha(&opening)) - 128).abs() <= 1);
        assert_eq!(alpha(&frame(0.22, false).0), 255);
        assert_eq!(alpha(&frame(0.23, true).0), 255, "closing must not apply disabled-widget dimming");
        let closing = frame(0.32, false).0;
        assert!((i32::from(alpha(&closing)) - 128).abs() <= 1);
        let finished = frame(0.44, false);
        assert!(finished.1.contains(&texture));
        frame(0.7, false);
        let idle = frame(0.9, false).0;
        assert_eq!(idle.viewport_output[&egui::ViewportId::ROOT].repaint_delay, std::time::Duration::MAX);
        assert!(reader.image_preview.is_none());
    }

    #[test]
    fn preview_default_fit_enlarges_small_images_and_contains_wide_formulas() {
        let available = Vec2::new(960.0, 640.0);
        for source in [
            Vec2::new(320.0, 200.0),
            Vec2::new(3200.0, 2000.0),
            Vec2::new(1800.0, 60.0),
        ] {
            let scale = preview_fit_scale(source, available);
            let fitted = source * scale;
            assert!(fitted.x <= available.x + 0.01 && fitted.y <= available.y + 0.01);
            assert!((fitted.x - available.x).abs() < 0.01 || (fitted.y - available.y).abs() < 0.01);
        }
        assert_eq!(preview_fit_scale(Vec2::new(320.0, 200.0), available), 3.0);
        let source = Vec2::new(1600.0, 1000.0);
        let fitted = source * preview_fit_scale(source, Vec2::new(4000.0, 2500.0));
        assert!(fitted.x <= 1200.0 && fitted.y <= 900.0);
    }

    #[test]
    fn popup_side_bounds_never_move_back_over_body() {
        for side_space in [0.0, 25.0, 80.0, 180.0, 239.0, 240.0, 400.0, 700.0] {
            let body_right = 825.0;
            let viewport_right = body_right + 12.0 + 16.0 + side_space;
            let bounds = footnote_popup_side_bounds(body_right, viewport_right);
            if side_space <= 32.0 {
                assert!(bounds.is_none());
                continue;
            }
            let (x, minimum, maximum) = bounds.unwrap();
            assert_eq!(x, body_right + 12.0);
            assert!(x + maximum <= viewport_right - 16.0);
            assert_eq!(maximum, side_space.min(480.0));
            assert_eq!(minimum, side_space.min(240.0));
        }
    }

    #[test]
    fn focus_popup_allows_actions_and_highlight_toggles_without_repeats() {
        use crate::highlights::{
            HighlightRepository, HighlightResult, HighlightStore, StoredHighlight,
        };
        #[derive(Clone, Default)]
        struct Store(std::sync::Arc<std::sync::Mutex<Vec<StoredHighlight>>>);
        impl HighlightRepository for Store {
            fn highlights_for_book(&self, _: &str) -> HighlightResult<Vec<StoredHighlight>> {
                Ok(self.0.lock().unwrap().clone())
            }
            fn insert_highlight(&self, item: &StoredHighlight) -> HighlightResult<()> {
                self.0.lock().unwrap().push(item.clone());
                Ok(())
            }
            fn update_highlight(&self, _: &StoredHighlight) -> HighlightResult<bool> {
                Ok(true)
            }
            fn remove_highlight(&self, id: &str) -> HighlightResult<bool> {
                self.0.lock().unwrap().retain(|item| item.id != id);
                Ok(true)
            }
        }
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let store = Store::default();
        reader.highlight_store = HighlightStore::from_repository(store.clone());
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        assert!(reader.focus_has_annotatable_units());
        reader.ui.sidebar_open = false;
        reader.ui.focus_footnotes_visible = true;
        let ctx = egui::Context::default();
        let send = |reader: &mut DesktopReader, shortcut: egui::KeyboardShortcut, pressed: bool| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: shortcut.logical_key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: shortcut.modifiers,
                    }],
                    ..Default::default()
                },
                |_| reader.keyboard_shortcuts(&ctx, false),
            );
            output.textures_delta.clear();
        };
        let settle=|reader:&mut DesktopReader|{
            let deadline=Instant::now()+Duration::from_secs(5);
            loop {
                reader.poll_annotation_edits(&ctx);
                if !reader.annotation_edits.is_pending(){break;}
                assert!(Instant::now()<deadline);std::thread::sleep(Duration::from_millis(1));
            }
        };
        let highlight = reader.shortcuts.focus_highlight.primary().unwrap();
        send(&mut reader, highlight, true);
        settle(&mut reader);
        assert_eq!(reader.highlights.len(), 1);
        send(&mut reader, highlight, true);
        assert_eq!(
            reader.highlights.len(),
            1,
            "held key must not toggle repeatedly"
        );
        send(&mut reader, highlight, false);
        send(&mut reader, highlight, true);
        settle(&mut reader);
        assert!(reader.highlights.is_empty());
        assert!(store.0.lock().unwrap().is_empty());
        send(&mut reader, highlight, false);
        let mut draft = String::new();
        let mut output = ctx.run_ui(Default::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                ui.text_edit_singleline(&mut draft).request_focus();
            });
        });
        output.textures_delta.clear();
        assert!(ctx.text_edit_focused());
        send(&mut reader, highlight, true);
        assert!(
            reader.highlights.is_empty(),
            "typing must not highlight the reader"
        );
        ctx.memory_mut(egui::Memory::stop_text_input);
        assert!(!ctx.text_edit_focused());
        let structure = reader.shortcuts.focus_structure.primary().unwrap();
        assert!(reader.focus_has_structurable_units());
        let unit = &reader.focus_units[reader.focus_unit_index];
        let structure_key = crate::plugins::ParagraphStructureKey {
            section_index: unit.position.section_index,
            node: unit.structure_ranges[0].start.node.clone(),
        };
        assert!(
            reader
                .structure_source
                .can_structure(&structure_key)
                .unwrap()
        );
        assert!(!reader.focus_structure_is_active());
        send(&mut reader, structure, true);
        assert!(reader.structure_source.is_active(&structure_key));
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        reader.ui.focus_footnotes_visible = true;
        let chat = reader.shortcuts.focus_chat.primary().unwrap();
        send(&mut reader, chat, true);
        assert_eq!(reader.ui.assistant_panel, Some(AssistantPanel::Chat));
        assert!(!reader.ui.focus_footnotes_visible);
    }

    #[test]
    fn popup_allows_global_shortcuts_but_not_when_typing() {
        for action in 0..3 {
            for typing in [false, true] {
                let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
                reader.ui.sidebar_open = false;
                reader.ui.focus_footnotes_visible = true;
                reader.translation.enabled = true;
                let shortcut = match action {
                    0 => reader.shortcuts.return_to_shelf.primary().unwrap(),
                    1 => reader.shortcuts.toggle_translation.primary().unwrap(),
                    _ => reader.shortcuts.search.primary().unwrap(),
                };
                let ctx = egui::Context::default();
                let mut draft = String::new();
                if typing {
                    let mut output = ctx.run_ui(Default::default(), |root| {
                        egui::CentralPanel::default().show(root, |ui| {
                            ui.text_edit_singleline(&mut draft).request_focus();
                        });
                    });
                    output.textures_delta.clear();
                    assert!(ctx.text_edit_focused());
                }
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events: vec![egui::Event::Key {
                            key: shortcut.logical_key,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: shortcut.modifiers,
                        }],
                        ..Default::default()
                    },
                    |_| reader.keyboard_shortcuts(&ctx, false),
                );
                output.textures_delta.clear();
                match action {
                    0 => assert_eq!(reader.exit_requested, !typing),
                    1 => assert_eq!(reader.translation.enabled, typing),
                    _ => {
                        assert_eq!(reader.ui.sidebar_open, !typing);
                        if !typing {
                            assert_eq!(reader.ui.sidebar_tab, SidebarTab::Search);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn focus_note_target_keyboard_and_reopen_share_reference_without_moving_body() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        let owner = reader.focus_units[0].range.clone();
        reader.focus_units[0].footnotes = (1..=2)
            .map(|number| super::super::FocusFootnote {
                owner: Some(owner.clone()),
                stable_id: None,
                number,
                citation: None,
                text: format!("Footnote {number}. https://example.com/note/{number}"),
            })
            .collect();
        reader.focus_unit_index = 0;
        reader.ui.focus_footnotes_visible = true;
        reader.citation_popup_target = Some((owner.clone(), 0x2000_0002));
        let body_offset = reader.scroll_viewport.map(|viewport| viewport.offset_y);
        let ctx = egui::Context::default();
        let render = |reader: &mut DesktopReader| {
            for _ in 0..3 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            Vec2::new(1920.0, 1080.0),
                        )),
                        ..Default::default()
                    },
                    |_| {
                        reader.focus_footnote_overlay(
                            &ctx,
                            Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 900.0)),
                        )
                    },
                );
                assert!(
                    output.shapes.iter().all(|shape| {
                        !matches!(&shape.shape, egui::Shape::Text(text)
                        if text.galley.job.text.contains("use of widget ID"))
                    }),
                    "separate note website icons must not share a widget ID"
                );
                output.textures_delta.clear();
            }
        };
        let revision = reader.scene_revision;
        render(&mut reader);
        assert_eq!(
            reader.active_footnote_reference,
            Some((owner.clone(), 0x2000_0002))
        );
        assert!(
            reader.scene_revision > revision,
            "opening must refresh the GPU scene"
        );
        let revision = reader.scene_revision;
        render(&mut reader);
        assert_eq!(
            reader.scene_revision, revision,
            "unchanged active note should reuse the scene"
        );
        reader.ui.focus_footnote_scroll_delta = -100.0;
        render(&mut reader);
        assert_eq!(
            reader.active_footnote_reference,
            Some((owner.clone(), 0x2000_0001))
        );
        assert!(
            reader.scene_revision > revision,
            "switching notes must refresh the GPU scene"
        );
        assert_eq!(
            reader.scroll_viewport.map(|viewport| viewport.offset_y),
            body_offset
        );
        let revision = reader.scene_revision;
        reader.close_focus_footnotes();
        assert!(reader.active_footnote_reference.is_none());
        assert!(
            reader.scene_revision > revision,
            "closing must remove the GPU highlight"
        );
        reader.ui.focus_footnotes_visible = true;
        render(&mut reader);
        assert_eq!(reader.active_footnote_reference, Some((owner, 0x2000_0001)));
    }

    #[test]
    fn footnote_scroll_is_per_source_block_and_cleared_on_exit() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        let mut first = reader.focus_units[0].clone();
        first.footnotes = vec![super::super::FocusFootnote {
            owner: None,
            stable_id: None,
            number: 1,
            citation: None,
            text: "A long footnote with enough text to scroll. ".repeat(200),
        }];
        let mut second = first.clone();
        second.range.start.node.push_str("-another-block");
        reader.focus_units = vec![first, second];
        reader.focus_unit_index = 0;
        reader.ui.focus_footnotes_visible = true;
        let a = reader.footnote_scroll_key();
        reader.ui.focus_footnote_scroll_positions.insert(a, 180.0);
        let ctx = egui::Context::default();
        let render = |reader: &mut DesktopReader| {
            for _ in 0..3 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(1920.0, 1080.0),
                        )),
                        ..Default::default()
                    },
                    |_| {
                        reader.focus_footnote_overlay(
                            &ctx,
                            Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 900.0)),
                        )
                    },
                );
                output.textures_delta.clear();
            }
        };
        render(&mut reader);
        assert!((reader.ui.focus_footnote_scroll_positions[&a] - 180.0).abs() < 1.0);
        reader.focus_unit_index = 1;
        let b = reader.footnote_scroll_key();
        assert_ne!(a, b);
        render(&mut reader);
        assert_eq!(reader.ui.focus_footnote_scroll_positions[&b], 0.0);
        reader.focus_unit_index = 0;
        render(&mut reader);
        assert!((reader.ui.focus_footnote_scroll_positions[&a] - 180.0).abs() < 1.0);
        reader.focus_units[0].footnotes[0].text = "Shortened translation.".into();
        render(&mut reader);
        assert_eq!(reader.ui.focus_footnote_scroll_positions[&a], 0.0);
        reader.request_exit();
        assert!(reader.ui.focus_footnote_scroll_positions.is_empty());
    }

    #[test]
    fn popup_width_expands_to_fit_text_and_respects_side_space() {
        let (reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let mut renderer = super::super::footnote_layout::FootnoteRenderer::default();
        for (text, cap, expected) in [
            ("Smith, 1990".to_owned(), 480.0, 240.0),
            (
                "An extended explanatory footnote that cannot fit on a single line. ".repeat(8),
                480.0,
                480.0,
            ),
            (
                "An extended explanatory footnote that cannot fit on a single line. ".repeat(8),
                300.0,
                300.0,
            ),
        ] {
            let layout = renderer
                .layout_marked(
                    reader.source.as_ref(),
                    &text,
                    "[1]",
                    &ReaderStyle::default(),
                    14.0,
                    egui::Color32::BLACK,
                    egui::Color32::BLUE,
                    cap - 32.0,
                )
                .unwrap();
            assert_eq!(footnote_popup_width(&[layout], 240.0, cap), expected);
        }
        let text = "Churchland & Sejnowsky, 1992; Eliasmith, 2013";
        let layout = renderer
            .layout_marked(
                reader.source.as_ref(),
                text,
                "[1]",
                &ReaderStyle::default(),
                14.0,
                egui::Color32::BLACK,
                egui::Color32::BLUE,
                448.0,
            )
            .unwrap();
        assert!(!layout.wrapped);
        let width = footnote_popup_width(&[layout], 240.0, 480.0);
        assert!(width > 240.0 && width <= 480.0);
        let fitted = renderer
            .layout_marked(
                reader.source.as_ref(),
                text,
                "[1]",
                &ReaderStyle::default(),
                14.0,
                egui::Color32::BLACK,
                egui::Color32::BLUE,
                width - 32.0,
            )
            .unwrap();
        assert!(!fitted.wrapped);
    }

    #[test]
    #[ignore = "requires the local Reading in the Brain EPUB via TORTO_PRELUDE_BOOK"]
    fn local_chapter_prelude_keeps_two_focus_blocks_and_scoped_edge_shortcuts() {
        use crate::reader::*;
        struct EmptyHighlights;
        impl crate::highlights::HighlightRepository for EmptyHighlights {
            fn highlights_for_book(
                &self,
                _: &str,
            ) -> crate::highlights::HighlightResult<Vec<StoredHighlight>> {
                Ok(Vec::new())
            }
            fn insert_highlight(
                &self,
                _: &StoredHighlight,
            ) -> crate::highlights::HighlightResult<()> {
                panic!("read-only audit")
            }
            fn update_highlight(
                &self,
                _: &StoredHighlight,
            ) -> crate::highlights::HighlightResult<bool> {
                panic!("read-only audit")
            }
            fn remove_highlight(&self, _: &str) -> crate::highlights::HighlightResult<bool> {
                panic!("read-only audit")
            }
        }
        let path = std::path::PathBuf::from(std::env::var("TORTO_PRELUDE_BOOK").unwrap());
        let book = rebook_formats::open_file(&path).unwrap();
        let rewrite_source = std::sync::Arc::new(RewriteBookSource::new(book.source()));
        let settings = PluginSettings::default();
        let translation_source = std::sync::Arc::new(TranslationBookSource::new(
            rewrite_source.clone(),
            settings.translation_mode,
        ));
        let semantic_source =
            std::sync::Arc::new(crate::plugins::semantic_layout::SemanticLayoutSource::new(
                translation_source.clone(),
                rewrite_source.clone(),
            ));
        let structure_source =
            std::sync::Arc::new(ParagraphStructureSource::new(semantic_source.clone()));
        let source: std::sync::Arc<dyn BookSource> = structure_source.clone();
        let chapter = source
            .book()
            .table_of_contents
            .iter()
            .find(|entry| entry.label == "5 如何学习阅读")
            .unwrap();
        let target = chapter.href.clone().unwrap();
        let child_target = chapter.children[0].href.clone().unwrap();
        let mut session = ReaderSession::open(
            source.clone(),
            rebook_layout::LayoutViewport::new(800, 700).unwrap(),
            ReaderStyle {
                spread: SpreadMode::Scroll,
                typesetting: ReaderTypesetting::unified(),
                ..Default::default()
            },
        )
        .unwrap();
        session.go_to_href(&target).unwrap();
        let mut reader = DesktopReader::new(
            session,
            DesktopReaderResources {
                source,
                media_source: None,
                rewrite_source,
                translation_source,
                structure_source,
                semantic_source,
                pdf_ocr_controller: None,
                pdf_ocr_available: false,
                pdf_ocr_mode: PdfOcrViewMode::Original,
                cover: None,
                format: BookFormat::Epub,
                book_id: "prelude-audit".into(),
                display_metadata: BookDisplayMetadata {
                    id: "prelude-audit".into(),
                    title: "Audit".into(),
                    authors: Vec::new(),
                },
                pdf_metadata_missing: PdfMetadataMissing {
                    title: false,
                    authors: false,
                },
                highlight_store: HighlightStore::from_repository(EmptyHighlights),
                highlights: Vec::new(),
                progress_store: None,
                restored_source_range: None,
                plugin_settings: settings,
                language: AppLanguage::SimplifiedChinese,
                reading_mode: ReadingMode::Focus,

                configured_typesetting: Default::default(),
                focus_style: crate::preferences::FocusStyle::default(),
                hide_cursor_in_focus_mode: false,
                selection_granularity: SelectionGranularity::Paragraph,
                shortcuts: ShortcutPreferences::default(),
                sync_settings: SyncSettings::new_device(),
                sync_password: String::new(),
                source_path: path,
            },
        );
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        assert_eq!(reader.focus_units.len(), 2);
        assert!(reader.focus_units[0].text.starts_with("阅读学习涉及两个"));
        assert!(reader.focus_units[1].text.starts_with("尽管这些还只是"));
        assert!(reader.focus_units.iter().all(|unit| {
            reader.source.book().sections[unit.position.section_index].id == unit.range.start.spine
        }));
        let ctx = egui::Context::default();
        for (key, expected) in [(egui::Key::End, 1), (egui::Key::Home, 0)] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::CTRL,
                    }],
                    ..Default::default()
                },
                |_| {
                    assert!(reader.focus_edge_shortcut(&ctx, false));
                },
            );
            output.textures_delta.clear();
            assert_eq!(reader.focus_unit_index, expected);
        }
        let source_position = reader.focus_units[1].position;
        let snapshot = reader.reader.set_visible_position(source_position).unwrap();
        reader.install_snapshot(snapshot);
        assert!(std::sync::Arc::ptr_eq(
            &layout,
            &reader.current_scroll_layout().unwrap()
        ));
        reader
            .reader
            .go_to_adjacent_reading_unit(PageDirection::Next)
            .unwrap();
        assert_eq!(
            reader.reader.book().sections[reader.reader.location().section_index]
                .href
                .path(),
            child_target.path()
        );
        let child = reader.reader.current_reading_unit_source_ranges().unwrap();
        assert!(
            child
                .iter()
                .all(|range| range.start.spine != reader.focus_units[0].range.start.spine)
        );
        let child_layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&child_layout);
        let quote = reader.focus_units.first().unwrap();
        assert!(quote.text.starts_with("我希望，每个阅读者"));
        assert!(quote.text.contains("弗拉基米尔"));
        let activation = quote
            .rectangular_activation_rect
            .expect("quotation activation");
        let mut visible_text_lines = 0;
        for (index, page) in child_layout.pages.iter().enumerate() {
            for rect in page.page.source_rects(&quote.paint_ranges) {
                let top = child_layout.content_y(index, rect.y0 as f32);
                let bottom = child_layout.content_y(index, rect.y1 as f32);
                assert!(top >= activation.top() - 1.0 && bottom <= activation.bottom() + 1.0);
                assert!(rect.y0 >= f64::from(child_layout.page_origins[index]) - 1.0);
                assert!(
                    rect.y1
                        <= f64::from(
                            child_layout.page_origins[index] + child_layout.page_heights[index]
                        ) + 1.0
                );
                visible_text_lines += 1;
            }
        }
        assert!(
            visible_text_lines >= 3,
            "quotation body and attribution must survive subsection clipping"
        );
        eprintln!(
            "Verified: chapter title + 2 overview blocks; Ctrl+Home/End => 0/1; child subsection unchanged; physical-file transition reuses the same layout."
        );
    }

    #[test]
    #[ignore = "requires TORTO_PICTURE_BOOK"]
    fn local_picture_scroll_distances() {
        use crate::reader::*;
        struct EmptyHighlights;
        impl crate::highlights::HighlightRepository for EmptyHighlights {
            fn highlights_for_book(
                &self,
                _: &str,
            ) -> crate::highlights::HighlightResult<Vec<StoredHighlight>> {
                Ok(Vec::new())
            }
            fn insert_highlight(
                &self,
                _: &StoredHighlight,
            ) -> crate::highlights::HighlightResult<()> {
                panic!("read-only audit")
            }
            fn update_highlight(
                &self,
                _: &StoredHighlight,
            ) -> crate::highlights::HighlightResult<bool> {
                panic!("read-only audit")
            }
            fn remove_highlight(&self, _: &str) -> crate::highlights::HighlightResult<bool> {
                panic!("read-only audit")
            }
        }
        for (width, height) in [(800, 600), (1000, 800), (1400, 1000), (2560, 1319)] {
            let path = std::path::PathBuf::from(std::env::var("TORTO_PICTURE_BOOK").unwrap());
            let book = rebook_formats::open_file(&path).unwrap();
            let rewrite_source = std::sync::Arc::new(RewriteBookSource::new(book.source()));
            let settings = PluginSettings::default();
            let translation_source = std::sync::Arc::new(TranslationBookSource::new(
                rewrite_source.clone(),
                settings.translation_mode,
            ));
            let semantic_source =
                std::sync::Arc::new(crate::plugins::semantic_layout::SemanticLayoutSource::new(
                    translation_source.clone(),
                    rewrite_source.clone(),
                ));
            let structure_source =
                std::sync::Arc::new(ParagraphStructureSource::new(semantic_source.clone()));
            let source: std::sync::Arc<dyn BookSource> = structure_source.clone();
            let chapter = source
                .book()
                .table_of_contents
                .iter()
                .find(|entry| entry.label == "图版")
                .unwrap();
            let target = chapter.href.clone().unwrap();

            let mut session = ReaderSession::open(
                source.clone(),
                rebook_layout::LayoutViewport::new(width, height).unwrap(),
                ReaderStyle {
                    spread: SpreadMode::Scroll,
                    typesetting: ReaderTypesetting::unified(),
                    ..Default::default()
                },
            )
            .unwrap();
            session.go_to_href(&target).unwrap();
            let mut reader = DesktopReader::new(
                session,
                DesktopReaderResources {
                    source,
                    media_source: None,
                    rewrite_source,
                    translation_source,
                    structure_source,
                    semantic_source,
                    pdf_ocr_controller: None,
                    pdf_ocr_available: false,
                    pdf_ocr_mode: PdfOcrViewMode::Original,
                    cover: None,
                    format: BookFormat::Epub,
                    book_id: "prelude-audit".into(),
                    display_metadata: BookDisplayMetadata {
                        id: "prelude-audit".into(),
                        title: "Audit".into(),
                        authors: Vec::new(),
                    },
                    pdf_metadata_missing: PdfMetadataMissing {
                        title: false,
                        authors: false,
                    },
                    highlight_store: HighlightStore::from_repository(EmptyHighlights),
                    highlights: Vec::new(),
                    progress_store: None,
                    restored_source_range: None,
                    plugin_settings: settings,
                    language: AppLanguage::SimplifiedChinese,
                    reading_mode: ReadingMode::Focus,

                    configured_typesetting: Default::default(),
                    focus_style: crate::preferences::FocusStyle::default(),
                    hide_cursor_in_focus_mode: false,
                    selection_granularity: SelectionGranularity::Paragraph,
                    shortcuts: ShortcutPreferences::default(),
                    sync_settings: SyncSettings::new_device(),
                    sync_password: String::new(),
                    source_path: path,
                },
            );
            let layout = reader.current_scroll_layout().unwrap();
            reader.rebuild_focus_units(&layout);
            let mut checked = 0;
            for index in 0..reader.focus_units.len() {
                let unit = &reader.focus_units[index];
                if !unit.is_image || unit.rect.height() <= height as f32 {
                    continue;
                }
                let label = unit.text.chars().take(24).collect::<String>();
                let start = unit.target_offset(height as f32);
                let (_, end) = image_caption_scroll_bounds(unit, height as f32)
                    .or_else(|| {
                        focus_navigation_scroll_bounds(
                            unit.rect,
                            height as f32,
                            height as f32 * 0.5,
                            start,
                            None,
                        )
                    })
                    .unwrap();
                if let Some(caption) = unit.fitting_caption(height as f32)
                    && unit
                        .image_rect
                        .is_some_and(|image| image.height() <= height as f32)
                    && image_caption_scroll_bounds(unit, height as f32).is_some()
                {
                    assert!((end - caption.center().y).abs() < 0.01);
                    assert_eq!(
                        unit.navigation_target(
                            start,
                            height as f32,
                            start,
                            end,
                            PageDirection::Next
                        ),
                        Some(end)
                    );
                }
                reader.focus_unit_index = index;
                for scale in [1.0_f32, 1.25, 1.5, 2.0] {
                    reader.ui.focus_scroll_motion = None;
                    reader.focus_overflow_origin = None;
                    reader.focus_target_offset = None;
                    let mut offset = (start * scale).round() / scale;
                    let mut distances = Vec::new();
                    for direction in [PageDirection::Next, PageDirection::Previous] {
                        for step_index in 0..1000 {
                            reader.scroll_viewport = Some(ScrollViewportState {
                                offset_y: offset,
                                size: egui::vec2(width as f32, height as f32),
                            });
                            if !reader.scroll_within_tall_focus_unit(direction) {
                                break;
                            }
                            let motion = reader.ui.focus_scroll_motion.as_mut().unwrap();
                            let next = motion.target;
                            let distance = (next - offset).abs();
                            assert!(
                                distance > 1.0,
                                "tiny corrective step: {width}x{height} {label} scale={scale} delta={distance}"
                            );
                            assert!(step_index < 999, "scroll must reach its boundary");
                            distances.push(distance);
                            motion.advance(Duration::from_secs(1));
                            offset = (next * scale).round() / scale;
                            reader.ui.focus_scroll_motion = None;
                        }
                    }
                    // The last animation can finish before the viewport receives
                    // its final offset; that pending endpoint must win.
                    reader.focus_target_offset = Some(end);
                    reader.scroll_viewport.as_mut().unwrap().offset_y = end - 8.0;
                    assert!(!reader.scroll_within_tall_focus_unit(PageDirection::Next));
                    eprintln!(
                        "{width}x{height} unit={index} scale={scale} {label} distances={distances:?}"
                    );
                }
                if label.starts_with("图十四") {
                    reader.ui.focus_scroll_motion = None;
                    reader.focus_target_offset = None;
                    reader.focus_overflow_origin = None;
                    reader.scroll_viewport = Some(ScrollViewportState {
                        offset_y: start,
                        size: egui::vec2(width as f32, height as f32),
                    });
                    let ctx = egui::Context::default();
                    for _ in 0..100 {
                        if !reader.scroll_within_tall_focus_unit(PageDirection::Next) {
                            break;
                        }
                        let expected = reader.ui.focus_scroll_motion.unwrap().target;
                        let now = Instant::now();
                        reader.ui.last_motion_tick = Some(now);
                        let mut current = reader.scroll_viewport.unwrap().offset_y;
                        for frame in 1..=60 {
                            reader.advance_motion(now + Duration::from_millis(frame * 16));
                            current = reader
                                .ui
                                .focus_scroll_motion
                                .map(|motion| motion.value)
                                .or_else(|| reader.focus_target_offset.take())
                                .unwrap_or(current);
                            // Reproduce ScrollArea's large-coordinate size calculation.
                            let document_viewport = Rect::from_min_size(
                                Pos2::new(0.0, current),
                                egui::vec2(width as f32, height as f32),
                            );
                            reader.update_scroll_viewport(
                                &ctx,
                                ScrollViewportState {
                                    offset_y: current,
                                    size: document_viewport.size(),
                                },
                            );
                            if reader.ui.focus_scroll_motion.is_none() {
                                assert!(
                                    (current - expected).abs() < 1.0,
                                    "Figure 14 animation interrupted at {current}, expected {expected}"
                                );
                                break;
                            }
                        }
                        assert!((current - expected).abs() < 1.0);
                    }
                    assert!((reader.scroll_viewport.unwrap().offset_y - end).abs() < 1.0);
                }
                checked += 1;
            }
            assert!(checked > 0);
        }
    }

    #[test]
    fn focus_edges_use_semantic_unit_indices_and_handle_empty_content() {
        assert_eq!(focus_edge_index(0, false), None);
        assert_eq!(focus_edge_index(0, true), None);
        assert_eq!(focus_edge_index(1, false), Some(0));
        assert_eq!(focus_edge_index(1, true), Some(0));
        assert_eq!(focus_edge_index(5, false), Some(0));
        assert_eq!(focus_edge_index(5, true), Some(4));
    }

    #[test]
    fn held_focus_navigation_is_delayed_capped_and_never_catches_up() {
        let start = Instant::now();
        let mut repeat = FocusNavigationRepeat::default();
        let next = Some(PageDirection::Next);
        assert!(!repeat.poll(next, false, start));
        assert!(repeat.poll(next, true, start));
        for ms in [1, 100, 200, 349] {
            assert!(!repeat.poll(next, false, start + Duration::from_millis(ms)));
        }
        assert!(repeat.poll(next, false, start + Duration::from_millis(350)));
        assert!(!repeat.poll(next, false, start + Duration::from_millis(549)));
        assert!(repeat.poll(next, false, start + Duration::from_millis(550)));
        assert!(repeat.poll(next, false, start + Duration::from_secs(5)));
        assert!(!repeat.poll(next, false, start + Duration::from_secs(5)));
        assert!(!repeat.poll(None, false, start + Duration::from_secs(6)));
        assert!(!repeat.poll(next, false, start + Duration::from_secs(7)));
        assert!(repeat.poll(
            Some(PageDirection::Previous),
            true,
            start + Duration::from_secs(7)
        ));
        assert!(repeat.poll(next, true, start + Duration::from_millis(7050)));
    }

    #[test]
    fn chat_tab_reaches_skill_completion_before_panel_toggle() {
        let ctx = egui::Context::default();
        let shortcut = crate::preferences::ShortcutPreferences::default().focus_chat;
        let mut output = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |root| {
                assert_eq!(
                    ctx.input_mut(|input| {
                        focus_chat_shortcut_action(input, &shortcut, true, true)
                    }),
                    None
                );
                egui::CentralPanel::default().show(root, |ui| {
                    let input_id = ui.make_persistent_id("assistant-chat-input");
                    ui.memory_mut(|memory| memory.request_focus(input_id));
                    let commands = chat_command_suggestions("/");
                    assert!(!commands.is_empty());
                    let keys = assistant_composer_keys(ui, input_id, commands.len());
                    assert!(keys.input_had_focus);
                    assert!(keys.acceptance == AssistantSuggestionAcceptance::Tab);
                    assert!(!ui.input(|input| input.key_pressed(egui::Key::Tab)));
                });
            },
        );
        output.textures_delta.clear();
    }

    #[test]
    fn footnote_popup_only_scrolls_after_reaching_height_cap() {
        let ctx = egui::Context::default();
        // Reuse the same Area through growth and shrinkage to cover cached size.
        for rows in [1, 3, 20, 2] {
            for _ in 0..3 {
                let mut sizes = None;
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    egui::Area::new(egui::Id::unique("footnote-height-regression"))
                        .fixed_pos(egui::pos2(10.0, 10.0))
                        .default_size(egui::vec2(300.0, 40.0))
                        .show(ui.ctx(), |ui| {
                            ui.horizontal_top(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(280.0);
                                    let result = footnote_scroll_area(380.0).show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 9.0;
                                        for index in 0..rows {
                                            if index > 0 {
                                                ui.separator();
                                            }
                                            ui.allocate_exact_size(
                                                egui::vec2(260.0, 28.0),
                                                egui::Sense::hover(),
                                            );
                                        }
                                    });
                                    // ScrollAreaOutput.inner_rect is the pre-shrink
                                    // viewport; inspect the allocated UI instead.
                                    sizes = Some((result.content_size.y, ui.min_rect().height()));
                                });
                            });
                        });
                });
                output.textures_delta.clear();
                let (content, visible) = sizes.unwrap();
                if rows < 20 {
                    assert!(
                        (content - visible).abs() < 0.5,
                        "premature scroll: {rows} rows, content={content}, visible={visible}"
                    );
                } else {
                    assert!(content > visible);
                    assert!((visible - 380.0).abs() < 0.5);
                }
            }
        }
    }

    #[test]
    fn chat_shortcut_toggles_while_editing_and_ignores_key_repeat() {
        let ctx = egui::Context::default();
        let shortcut = crate::preferences::ShortcutPreferences::default().focus_chat;
        let mut open = false;
        let mut draft = "Unsent draft".to_owned();
        for (pressed, expected) in [
            (true, Some(FocusChatShortcutAction::Open)),
            (true, Some(FocusChatShortcutAction::IgnoreRepeat)),
            (false, None),
            (true, Some(FocusChatShortcutAction::Close)),
        ] {
            let primary = shortcut.primary().unwrap();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: primary.logical_key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: primary.modifiers,
                    }],
                    ..Default::default()
                },
                |root| {
                    let action = ctx.input_mut(|input| {
                        focus_chat_shortcut_action(input, &shortcut, open, false)
                    });
                    assert_eq!(action, expected);
                    if action == Some(FocusChatShortcutAction::Close) {
                        assert!(ctx.text_edit_focused());
                    }
                    match action {
                        Some(FocusChatShortcutAction::Open) => open = true,
                        Some(FocusChatShortcutAction::Close) => {
                            open = false;
                            ctx.memory_mut(egui::Memory::stop_text_input);
                        }
                        _ => {}
                    }
                    egui::CentralPanel::default().show(root, |ui| {
                        if open {
                            ui.add(
                                egui::TextEdit::singleline(&mut draft)
                                    .id(egui::Id::unique("chat-shortcut-test")),
                            )
                            .request_focus();
                        }
                    });
                },
            );
            output.textures_delta.clear();
        }
        assert!(!open);
        assert_eq!(draft, "Unsent draft");
    }

    fn reference(kind: ChatReferenceKind, label: &str, description: &str) -> ChatReference {
        ChatReference {
            id: "test".into(),
            kind,
            label: label.into(),
            description: description.into(),
            link: "link://test".into(),
            excerpt: None,
        }
    }

    #[test]
    fn streaming_message_citations_are_forwarded_to_navigation() {
        let mut clicked = None;

        capture_clicked_citation(&mut clicked, Some("link://j/3/n4".into()));

        assert_eq!(clicked.as_deref(), Some("link://j/3/n4"));
    }

    #[test]
    fn focus_annotation_editor_uses_content_height_for_an_empty_draft() {
        egui::__run_test_ui(|ui| {
            ui.set_max_height(300.0);
            let mut draft = AnnotationDraft {
                note: String::new(),
                focus_pending: false,
            };
            let response = focus_assistant_frame(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                ui.set_width(318.0);
                focus_annotation_editor(
                    ui,
                    &mut draft,
                    crate::preferences::AppLanguage::SimplifiedChinese,
                )
            });

            assert!(response.response.rect.height() < 72.0);
        });
    }

    #[test]
    fn focus_annotation_editor_centers_single_line_text_and_hint() {
        for (note, label) in [
            ("One thought", "One thought"),
            ("", "Write down what you are thinking"),
        ] {
            let ctx = egui::Context::default();
            let frame = focus_assistant_frame(egui::Margin::symmetric(10, 6));
            let mut frame_rect = Rect::NOTHING;
            let output = ctx.run_ui(Default::default(), |ui| {
                let mut draft = AnnotationDraft {
                    note: note.into(),
                    focus_pending: false,
                };
                let response = frame.show(ui, |ui| {
                    ui.set_width(318.0);
                    focus_annotation_editor(ui, &mut draft, AppLanguage::English)
                });
                frame_rect = response.response.rect;
            });
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text),
                    _ => None,
                })
                .expect("the editor paints the single-line text");
            let text_center = text.pos.y + text.galley.size().y / 2.0;
            let content_height = frame_rect.height() - frame.total_margin().sum().y;

            assert!((content_height - TOOLBAR_CONTROL_SIZE).abs() < 0.5);
            assert!((text_center - frame_rect.center().y).abs() < 0.5);
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn focus_annotation_editor_caps_the_viewport_at_four_lines() {
        let ctx = egui::Context::default();
        for (note, visible_rows) in [
            ("One\nTwo", 2.0),
            ("One\nTwo\nThree\nFour", 4.0),
            ("One\nTwo\nThree\nFour\nFive", 4.0),
        ] {
            ctx.run_ui(Default::default(), |ui| {
                let line_height = ui.text_style_height(&egui::TextStyle::Body)
                    + ui.spacing().extra_text_line_spacing;
                let mut draft = AnnotationDraft {
                    note: note.into(),
                    focus_pending: false,
                };
                let frame = focus_assistant_frame(egui::Margin::symmetric(10, 6));
                let response = frame.show(ui, |ui| {
                    ui.set_width(318.0);
                    focus_annotation_editor(ui, &mut draft, AppLanguage::English)
                });
                let content_height = response.response.rect.height() - frame.total_margin().sum().y;
                let expected_height = (line_height * visible_rows).max(TOOLBAR_CONTROL_SIZE);

                assert!((content_height - expected_height).abs() < 0.5);
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn annotation_enter_submits_but_shift_enter_empty_notes_and_ime_do_not() {
        for (note, modifiers, ime, expected) in [
            ("Note", egui::Modifiers::NONE, false, true),
            ("Note", egui::Modifiers::SHIFT, false, false),
            (" ", egui::Modifiers::NONE, false, false),
            ("Note", egui::Modifiers::NONE, true, false),
        ] {
            egui::__run_test_ui(|ui| {
                let id = ui.scope_id().with("annotation-test");
                ui.memory_mut(|memory| memory.request_focus(id));
                ui.input_mut(|input| {
                    input.events.clear();
                    input.events.push(egui::Event::Key { key: egui::Key::Enter,
                        physical_key: None, pressed: true, repeat: false, modifiers });
                    if ime { input.events.push(egui::Event::Ime(egui::ImeEvent::Commit("文".into()))); }
                });
                assert_eq!(annotation_submit_requested(ui, id, note), expected);
            });
        }
    }

    #[test]
    fn windows_ctrl_h_keeps_text_fields_unchanged() {
        egui::__run_test_ui(|ui| {
            ui.ctx().set_os(egui::os::OperatingSystem::Windows);
            let id = ui.scope_id().with("ctrl-h-test");
            ui.memory_mut(|memory| memory.request_focus(id));
            ui.input_mut(|input| {
                input.events.clear();
                input.events.push(egui::Event::Key { key: egui::Key::H,
                    physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::CTRL });
            });
            let mut value = "Keep these characters".to_owned();
            ui.add(egui::TextEdit::singleline(&mut value).id(id));
            assert_eq!(value, "Keep these characters");
        });
    }

    #[test]
    fn focus_scrollbar_offset_targets_the_nearest_paragraph() {
        let rects = [
            Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(300.0, 80.0)),
            Rect::from_min_size(Pos2::new(0.0, 320.0), Vec2::new(300.0, 80.0)),
            Rect::from_min_size(Pos2::new(0.0, 720.0), Vec2::new(300.0, 80.0)),
        ];

        assert_eq!(
            focus_unit_index_for_scroll_offset(rects, 300.0, 600.0),
            Some(1)
        );
        assert_eq!(
            focus_unit_index_for_scroll_offset(rects, 690.0, 600.0),
            Some(2)
        );
    }

    #[test]
    fn focus_toolbar_opens_chat_from_the_bottom_button() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        reader.ui.focus_actions_visible = true;
        reader.ui.assistant_panel = None;
        let ctx = egui::Context::default();
        let page = Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let frame = |reader: &mut DesktopReader, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(page),
                    events,
                    ..Default::default()
                },
                |_| reader.focus_actions_overlay(&ctx, page),
            );
            output.textures_delta.clear();
            output.shapes
        };
        // Allow the floating area to measure itself before inspecting the buttons.
        let _ = frame(&mut reader, vec![]);
        let shapes = frame(&mut reader, vec![]);
        let buttons: Vec<_> = shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Circle(circle) => Some(circle.center),
                _ => None,
            })
            .collect();
        assert_eq!(buttons.len(), 5);
        let pos = *buttons.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        for pressed in [true, false] {
            let _ = frame(
                &mut reader,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(matches!(
            reader.ui.assistant_panel,
            Some(super::super::AssistantPanel::Chat)
        ));
        assert!(!reader.ui.focus_actions_visible);
    }

    #[test]
    fn focus_mode_shortcuts_match_the_reader_contract() {
        let shortcuts = crate::preferences::ShortcutPreferences::default();
        assert!(!shortcuts.search.is_empty());
        assert!(!shortcuts.copy.is_empty());
        assert!(shortcuts
            .focus_actions
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::Space
            )));
        assert!(shortcuts
            .focus_chat
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::Tab
            )));
        assert!(shortcuts
            .focus_highlight
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::Num1
            )));
        assert!(shortcuts
            .focus_note
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::Num2
            )));
        assert!(shortcuts
            .focus_structure
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::Num3
            )));
        assert!(shortcuts
            .focus_footnotes
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::AltLeft
            )));
        assert!(shortcuts
            .previous_section
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowLeft
            )));
        assert!(shortcuts
            .previous_section
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::A
            )));
        assert!(shortcuts
            .next_section
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowRight
            )));
        assert!(shortcuts
            .next_section
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::D
            )));
        assert!(shortcuts
            .previous_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowUp
            )));
        assert!(shortcuts
            .previous_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::W
            )));
        assert!(shortcuts
            .next_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::ArrowDown
            )));
        assert!(shortcuts
            .next_page_or_paragraph
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::NONE,
                egui::Key::S
            )));
        assert!(shortcuts
            .focus_extend_selection_previous
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::SHIFT,
                egui::Key::ArrowUp
            )));
        assert!(shortcuts
            .focus_extend_selection_next
            .contains(&egui::KeyboardShortcut::new(
                egui::Modifiers::SHIFT,
                egui::Key::ArrowDown
            )));
    }

    #[test]
    fn classic_left_and_right_switch_reading_units() {
        assert_eq!(
            classic_navigation_action(true, false, false, false, false, false, false),
            Some(ClassicNavigationAction::PreviousReadingUnit)
        );
        assert_eq!(
            classic_navigation_action(false, true, false, false, false, false, false),
            Some(ClassicNavigationAction::NextReadingUnit)
        );
    }

    #[test]
    fn classic_vertical_navigation_still_turns_pages() {
        assert_eq!(
            classic_navigation_action(false, false, true, false, false, false, false),
            Some(ClassicNavigationAction::PreviousPage)
        );
        assert_eq!(
            classic_navigation_action(false, false, false, true, false, false, false),
            Some(ClassicNavigationAction::NextPage)
        );
    }

    #[test]
    fn toc_keyboard_navigation_starts_from_the_active_row_and_stays_in_bounds() {
        assert_eq!(
            next_toc_keyboard_row(None, Some(2), 5, PageDirection::Next),
            Some(3)
        );
        assert_eq!(
            next_toc_keyboard_row(None, Some(2), 5, PageDirection::Previous),
            Some(1)
        );
        assert_eq!(
            next_toc_keyboard_row(Some(4), Some(2), 5, PageDirection::Next),
            Some(4)
        );
        assert_eq!(
            next_toc_keyboard_row(Some(0), Some(2), 5, PageDirection::Previous),
            Some(0)
        );
        assert_eq!(
            next_toc_keyboard_row(None, None, 5, PageDirection::Next),
            Some(0)
        );
        assert_eq!(
            next_toc_keyboard_row(None, None, 5, PageDirection::Previous),
            Some(4)
        );
        assert_eq!(
            next_toc_keyboard_row(None, None, 0, PageDirection::Next),
            None
        );
    }

    #[test]
    fn pinned_classic_toc_leaves_vertical_navigation_to_the_reader() {
        assert!(!toc_keyboard_navigation_enabled(false, true));
        assert!(toc_keyboard_navigation_enabled(false, false));
        assert!(toc_keyboard_navigation_enabled(true, true));
    }

    #[test]
    fn horizontal_toc_navigation_only_changes_expandable_rows() {
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Expand, true, false),
            Some(true)
        );
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Collapse, true, true),
            Some(false)
        );
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Expand, true, true),
            None
        );
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Collapse, true, false),
            None
        );
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Expand, false, false),
            None
        );
        assert_eq!(
            toc_expansion_target(TocKeyboardAction::Collapse, false, false),
            None
        );
    }

    #[test]
    fn bare_alt_triggers_only_after_an_uninterrupted_release() {
        let mut state = ModifierTapState::Idle;
        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::CleanPress
        ));
        assert_eq!(state, ModifierTapState::Armed);
        assert!(advance_modifier_tap(&mut state, ModifierTapInput::Release));
        assert_eq!(state, ModifierTapState::Idle);

        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::CleanPress
        ));
        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::OtherInput
        ));
        assert_eq!(state, ModifierTapState::Cancelled);
        assert!(!advance_modifier_tap(&mut state, ModifierTapInput::Release));
        assert_eq!(state, ModifierTapState::Idle);
    }

    #[test]
    fn bare_alt_candidate_is_cancelled_by_chords_and_focus_loss() {
        let mut state = ModifierTapState::Idle;
        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::ChordedPress
        ));
        assert!(!advance_modifier_tap(&mut state, ModifierTapInput::Release));

        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::CleanPress
        ));
        assert!(!advance_modifier_tap(
            &mut state,
            ModifierTapInput::FocusLost
        ));
        assert_eq!(state, ModifierTapState::Idle);
        assert!(!advance_modifier_tap(&mut state, ModifierTapInput::Release));
    }

    #[test]
    fn modifier_tap_mode_is_limited_to_the_bare_left_alt_binding() {
        assert!(is_bare_left_alt_shortcut(egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::AltLeft
        )));
        assert!(!is_bare_left_alt_shortcut(egui::KeyboardShortcut::new(
            egui::Modifiers::ALT,
            egui::Key::F
        )));
        assert!(!is_bare_left_alt_shortcut(egui::KeyboardShortcut::new(
            egui::Modifiers::NONE,
            egui::Key::AltRight
        )));
    }

    #[test]
    fn cursor_hiding_requires_auto_hide_idle_and_unblocked_reader() {
        assert!(should_hide_reader_cursor(true, true, false, false, false));
        assert!(!should_hide_reader_cursor(false, true, false, false, false));
        assert!(!should_hide_reader_cursor(true, false, false, false, false));
        assert!(!should_hide_reader_cursor(true, true, true, false, false));
        assert!(!should_hide_reader_cursor(true, true, false, true, false));
        assert!(!should_hide_reader_cursor(true, true, false, false, true));
    }

    #[test]
    fn escape_only_requests_close_for_the_reader_menu() {
        assert!(reader_menu_close_requested(ReaderOverlay::Menu, true));
        assert!(!reader_menu_close_requested(ReaderOverlay::Menu, false));
        assert!(!reader_menu_close_requested(ReaderOverlay::None, true));
    }

    #[test]
    fn assistant_selection_autoscroll_only_activates_near_vertical_edges() {
        let viewport = Rect::from_min_size(Pos2::new(20.0, 100.0), Vec2::new(300.0, 400.0));
        let frame_dt = 1.0 / 60.0;

        assert!(
            assistant_selection_autoscroll_delta(
                Pos2::new(120.0, viewport.top() + 4.0),
                viewport,
                frame_dt,
            ) < 0.0
        );
        assert!(
            assistant_selection_autoscroll_delta(
                Pos2::new(120.0, viewport.bottom() - 4.0),
                viewport,
                frame_dt,
            ) > 0.0
        );
        assert!(
            assistant_selection_autoscroll_delta(viewport.center(), viewport, frame_dt).abs()
                <= f32::EPSILON
        );
        assert!(
            assistant_selection_autoscroll_delta(
                Pos2::new(viewport.right() + 1.0, viewport.bottom()),
                viewport,
                frame_dt,
            )
            .abs()
                <= f32::EPSILON
        );
    }

    #[test]
    fn only_original_pdf_layout_tracks_the_page_image_left_edge() {
        assert!(uses_pdf_page_alignment(
            rebook_formats::BookFormat::Pdf,
            PdfOcrViewMode::Original,
        ));
        assert!(!uses_pdf_page_alignment(
            rebook_formats::BookFormat::Pdf,
            PdfOcrViewMode::Reflow,
        ));
        assert!(!uses_pdf_page_alignment(
            rebook_formats::BookFormat::Epub,
            PdfOcrViewMode::Original,
        ));
    }

    #[test]
    fn modifier_tap_event_stream_distinguishes_alt_from_alt_chords() {
        let key = |key, pressed, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let mut state = ModifierTapState::Idle;
        assert!(modifier_tap_triggered(
            &mut state,
            &[
                key(egui::Key::AltLeft, true, egui::Modifiers::ALT),
                key(egui::Key::AltLeft, false, egui::Modifiers::NONE),
            ],
            egui::Key::AltLeft,
        ));

        assert!(!modifier_tap_triggered(
            &mut state,
            &[
                key(egui::Key::AltLeft, true, egui::Modifiers::ALT),
                key(egui::Key::F, true, egui::Modifiers::ALT),
                key(egui::Key::F, false, egui::Modifiers::ALT),
                key(egui::Key::AltLeft, false, egui::Modifiers::NONE),
            ],
            egui::Key::AltLeft,
        ));

        assert!(!modifier_tap_triggered(
            &mut state,
            &[
                key(egui::Key::AltLeft, true, egui::Modifiers::ALT),
                key(egui::Key::Tab, true, egui::Modifiers::ALT),
                egui::Event::WindowFocused(false),
            ],
            egui::Key::AltLeft,
        ));
        assert_eq!(state, ModifierTapState::Idle);
    }

    #[test]
    fn modifier_tap_event_stream_rejects_altgr_and_other_modifiers() {
        let key = |key, pressed, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let ctrl_alt = egui::Modifiers::CTRL | egui::Modifiers::ALT;
        let mut state = ModifierTapState::Idle;
        assert!(!modifier_tap_triggered(
            &mut state,
            &[
                key(egui::Key::ControlLeft, true, egui::Modifiers::CTRL),
                key(egui::Key::AltRight, true, ctrl_alt),
                key(egui::Key::AltRight, false, egui::Modifiers::CTRL),
                key(egui::Key::ControlLeft, false, egui::Modifiers::NONE),
            ],
            egui::Key::AltLeft,
        ));
        assert_eq!(state, ModifierTapState::Idle);

        assert!(!modifier_tap_triggered(
            &mut state,
            &[
                key(egui::Key::AltLeft, true, ctrl_alt),
                key(egui::Key::AltLeft, false, egui::Modifiers::CTRL),
            ],
            egui::Key::AltLeft,
        ));
        assert_eq!(state, ModifierTapState::Idle);
    }

    #[test]
    fn ocr_reflow_images_support_preview_without_treating_pdf_pages_as_images() {
        assert!(!supports_image_preview(
            rebook_formats::BookFormat::Pdf,
            PdfOcrViewMode::Original,
        ));
        assert!(supports_image_preview(
            rebook_formats::BookFormat::Pdf,
            PdfOcrViewMode::Reflow,
        ));
        assert!(supports_image_preview(
            rebook_formats::BookFormat::Epub,
            PdfOcrViewMode::Original,
        ));
    }

    #[test]
    fn selection_toolbar_anchors_to_the_last_rect_on_the_visible_spread() {
        let position = |page_index| rebook_reader::ReaderPosition {
            section_index: 0,
            segment_index: 0,
            page_index,
        };
        let rect = |page_index, x| rebook_reader::ReaderSelectionRect {
            position: position(page_index),
            x,
            y: 20.0,
            width: 30.0,
            height: 18.0,
        };
        let rects = [rect(0, 40.0), rect(1, 650.0), rect(2, 40.0)];

        assert_eq!(
            last_visible_selection_rect(&rects, &[position(0), position(1)]),
            Some(rects[1])
        );
    }

    #[test]
    fn page_wheel_remains_available_when_a_selection_toolbar_overlays_the_page() {
        // The toolbar lives in a foreground Area, so the page response itself is
        // no longer `hovered`. Physical containment is the relevant condition.
        assert!(page_wheel_input_allowed(true, false));
    }

    #[test]
    fn page_wheel_stays_blocked_by_modal_reader_interactions() {
        assert!(!page_wheel_input_allowed(false, false));
        assert!(!page_wheel_input_allowed(true, true));
    }

    #[test]
    fn reference_rows_show_only_user_facing_content() {
        let language = crate::preferences::AppLanguage::SimplifiedChinese;
        assert_eq!(
            chat_reference_suggestion_label(
                &reference(ChatReferenceKind::Book, "全文", "Structured Writing"),
                language,
            ),
            "全文  Structured Writing"
        );
        assert_eq!(
            chat_reference_suggestion_label(
                &reference(
                    ChatReferenceKind::Section,
                    "Chapter 7. Rhetorical Structure",
                    "当前章节 · 7",
                ),
                language,
            ),
            "章节  Chapter 7. Rhetorical Structure"
        );
        assert_eq!(
            chat_reference_suggestion_label(
                &reference(ChatReferenceKind::Book, "全文", "整本书"),
                language,
            ),
            "全文"
        );
    }

    #[test]
    fn assistant_suggestion_popup_elides_command_and_reference_labels() {
        let ctx = egui::Context::default();
        let anchor = Rect::from_min_size(egui::pos2(40.0, 100.0), egui::vec2(104.0, 32.0));
        let commands = chat_command_suggestions("/summary");
        let references = [reference(
            ChatReferenceKind::Section,
            "A chapter title much longer than the available width\nwith a second line",
            "Current chapter",
        )];
        for (references, commands, prefix) in [
            (&[][..], commands.as_slice(), "/summary"),
            (references.as_slice(), &[][..], "Chapter"),
        ] {
            let render = || {
                let mut output = ctx.run_ui(Default::default(), |ui| {
                    assistant_suggestion_popup(
                        ui, anchor, references, commands, 0, AppLanguage::English,
                    );
                });
                output.textures_delta.clear();
                output.shapes
            };
            // The Area's first frame measures the popup without painting it.
            render();
            let shapes = render();
            let (text, clip) = shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().starts_with(prefix) => {
                        Some((text, shape.clip_rect))
                    }
                    _ => None,
                })
                .expect("the popup paints the candidate label");
            assert!(text.galley.elided);
            assert_eq!(text.galley.rows.len(), 1);
            assert!(text.galley.rows[0].text().ends_with('…'));

            let mut rects = shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) => Some(rect),
                _ => None,
            });
            let row = rects
                .clone()
                .find(|rect| rect.stroke.is_empty())
                .expect("selected candidate background")
                .rect;
            let frame = rects
                .find(|rect| !rect.stroke.is_empty())
                .expect("popup border")
                .visual_bounding_rect();
            let content = row.shrink2(egui::vec2(10.0, 0.0));
            assert!(frame.contains_rect(row));
            assert!(frame.width() <= anchor.width());
            assert_eq!(clip, content);
            assert!(text.galley.size().x <= content.width());
        }
    }

    #[test]
    fn narrow_assistant_text_edit_elides_and_centers_its_hint() {
        let ctx = egui::Context::default();
        let hint = "Ask this book, type / for skills or @ to reference…";
        let mut input = String::new();
        let mut input_rect = Rect::NOTHING;
        let mut row_height = 0.0;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.set_width(80.0);
            row_height = assistant_input_row_height(ui);
            input_rect = centered_assistant_text_edit(
                ui,
                &mut input,
                egui::Id::unique("narrow-assistant-hint"),
                80.0,
                row_height,
                hint,
            )
            .response
            .rect;
        });
        output.textures_delta.clear();
        let text = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == hint => Some(text),
                _ => None,
            })
            .expect("the composer paints the empty input's hint");
        assert!(input.is_empty());
        assert!(text.galley.elided);
        assert_eq!(text.galley.rows.len(), 1);
        assert!(text.galley.rows[0].text().ends_with('…'));
        assert_eq!(input_rect.height(), row_height);
        assert!(input_rect.contains_rect(text.visual_bounding_rect()));
        let text_center = text.pos.y + text.galley.size().y * 0.5;
        assert!((text_center - input_rect.center().y).abs() <= 0.5);
    }

    #[test]
    fn narrow_assistant_text_edit_wraps_and_scrolls_past_four_rows() {
        let ctx = egui::Context::default();
        let input_id = egui::Id::unique("narrow-assistant-wrapped-input");
        let render = |input: &mut String, events| {
            let mut layout = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let width = 84.0;
                    ui.set_width(width);
                    let line_height = ui.text_style_height(&egui::TextStyle::Body)
                        + ui.spacing().extra_text_line_spacing;
                    let scroll_id = ui.make_persistent_id(egui::IdSalt::new((input_id, "scroll")));
                    let edit = centered_assistant_text_edit(
                        ui,
                        input,
                        input_id,
                        width,
                        assistant_input_row_height(ui),
                        "Hint",
                    );
                    let scroll_offset = egui::scroll_area::State::load(&ctx, scroll_id)
                        .map_or(0.0, |state| state.clamped_offset().y);
                    layout = Some((
                        ui.min_rect(),
                        edit.galley.rows.len(),
                        line_height,
                        scroll_offset,
                    ));
                },
            );
            output.textures_delta.clear();
            let (viewport, rows, line_height, scroll_offset) = layout.unwrap();
            let expected_height = line_height * rows.min(4) as f32;
            assert!((viewport.height() - expected_height).abs() <= 0.5);
            (rows, viewport.center(), scroll_offset)
        };

        let (rows, _, offset) = render(&mut "words that wrap at this width".into(), vec![]);
        assert!((2..=4).contains(&rows));
        assert_eq!(offset, 0.0);

        let mut input = "words that keep wrapping ".repeat(8);
        let (rows, pointer, offset) = render(&mut input, vec![]);
        assert!(rows > 4);
        assert_eq!(offset, 0.0);
        let (_, _, offset) = render(
            &mut input,
            vec![
                egui::Event::PointerMoved(pointer),
                egui::Event::MouseWheel {
                    source: egui::MouseWheelSource::Unknown,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -50.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                },
            ],
        );
        assert!(offset > 0.0);
    }

    #[test]
    fn centered_assistant_composer_aligns_text_and_icons_in_popup_and_sidebar() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.plugin_settings.providers[0].kind = crate::plugins::AiProviderKind::Mistral;
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for sidebar in [false, true] {
            for search in [false, true] {
                reader.plugin_settings.web_search.enabled = search;
                for (input, scale, font_size) in [("", 1.0, 14.0), ("One question", 2.0, 32.0)] {
                    reader.chat.input = input.into();
                    let ctx = egui::Context::default();
                    crate::ui::configure(
                        &ctx,
                        &Default::default(),
                        rebook_layout::default_monospace_font(),
                        AppLanguage::English,
                        runtime.handle(),
                    );
                    ctx.set_pixels_per_point(scale);
                    ctx.all_styles_mut(|style| {
                        style
                            .text_styles
                            .get_mut(&egui::TextStyle::Body)
                            .unwrap()
                            .size = font_size;
                    });
                    let mut capsule = Rect::NOTHING;
                    let mut input_rect = Rect::NOTHING;
                    let mut output = ctx.run_ui(Default::default(), |ui| {
                        let frame = if sidebar {
                            egui::Frame::NONE
                        } else {
                            focus_assistant_frame(egui::Margin::symmetric(10, 6))
                        };
                        let response = frame.show(ui, |ui| {
                            ui.set_width(318.0);
                            let id = ui.make_persistent_id("centered-input-test");
                            reader.assistant_composer_input(ui, id, sidebar, sidebar)
                        });
                        capsule = if sidebar {
                            response.inner.composer_rect
                        } else {
                            response.response.rect
                        };
                        input_rect = response.inner.input_response.rect;
                    });
                    let textures = std::mem::take(&mut output.textures_delta.set);
                    output.textures_delta.clear();

                    let label = if input.is_empty() {
                        "Ask this book"
                    } else {
                        input
                    };
                    let text = output
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text().starts_with(label) => {
                                Some(text)
                            }
                            _ => None,
                        })
                        .expect("the composer paints the input or its hint");
                    let center = capsule.center().y;
                    let tolerance = 0.55 / scale;
                    assert!((input_rect.center().y - center).abs() < tolerance);
                    let text_center = text.pos.y + text.galley.size().y * 0.5;
                    assert!(
                        (text_center - center).abs() < tolerance,
                        "text: {text_center}, row: {center}"
                    );

                    let mut icons = 0;
                    for shape in &output.shapes {
                        let egui::Shape::Rect(image_rect) = &shape.shape else {
                            continue;
                        };
                        let Some(brush) = &image_rect.brush else {
                            continue;
                        };
                        let rect = image_rect.rect;
                        assert!(capsule.contains_rect(rect) && rect.left() >= input_rect.right());
                        let deltas = textures.get(&brush.fill_texture_id).expect("icon texture");
                        let egui::ImageData::Color(image) = &deltas[0].image;
                        let (mut weight, mut weighted_y) = (0.0, 0.0);
                        for (index, pixel) in image.pixels.iter().enumerate() {
                            let alpha = f32::from(pixel.a());
                            let y = (index / image.width()) as f32 + 0.5;
                            weight += alpha;
                            weighted_y += alpha * y;
                        }
                        let ink_center =
                            rect.top() + rect.height() * weighted_y / (weight * image.height() as f32);
                        assert!(
                            (ink_center - center).abs() < tolerance,
                            "icon: {ink_center}, row: {center}"
                        );
                        icons += 1;
                    }
                    assert_eq!(icons, if search { 2 } else { 1 });
                }
            }
        }
    }

    #[test]
    fn long_toc_labels_are_elided_to_the_sidebar_row() {
        fn measured_width(text: &str) -> f32 {
            f32::from(u16::try_from(text.chars().count()).unwrap_or(u16::MAX)) * 10.0
        }

        let original = "Separate font system that any application can use";
        let (display, elided) = elide_text_to_width(original, 170.0, measured_width);

        assert!(elided);
        assert!(display.ends_with('…'));
        assert!(measured_width(&display) <= 170.0);
        assert!(display.len() < original.len());
    }

    #[test]
    fn toc_click_at_bottom_suppresses_only_the_next_reposition() {
        let mut marker = Some("old".into());

        update_toc_scroll_marker(
            &mut marker,
            true,
            Some("clicked"),
            Some("old".into()),
            false,
            true,
        );

        assert_eq!(marker.as_deref(), Some("clicked"));
    }

    #[test]
    fn toc_click_away_from_bottom_keeps_normal_animated_repositioning() {
        let mut marker = Some("old".into());

        update_toc_scroll_marker(
            &mut marker,
            false,
            Some("clicked"),
            Some("old".into()),
            false,
            true,
        );

        assert_eq!(marker.as_deref(), Some("old"));
    }

    #[test]
    fn only_bottom_pinned_rows_suppress_repositioning_at_the_end() {
        let item_spacing = 4.0;
        let row_count = 2_034;
        let viewport_height = 400.0;
        let content_height = toc_content_height(row_count, item_spacing);
        let viewport = Rect::from_min_max(
            Pos2::new(0.0, content_height - viewport_height),
            Pos2::new(240.0, content_height),
        );

        assert!(toc_navigation_keeps_bottom_offset(
            viewport,
            content_height,
            row_count - 1,
            item_spacing,
        ));
        assert!(!toc_navigation_keeps_bottom_offset(
            viewport,
            content_height,
            row_count - 10,
            item_spacing,
        ));
    }

    #[test]
    fn virtual_toc_range_does_not_backfill_rows_at_the_bottom_boundary() {
        let row_stride = 40.0;
        let total_rows = 2_034;
        let viewport_before_boundary =
            Rect::from_min_max(Pos2::new(0.0, 80_940.0), Pos2::new(240.0, 81_319.9));
        let viewport_after_boundary =
            Rect::from_min_max(Pos2::new(0.0, 80_940.0), Pos2::new(240.0, 81_320.1));

        assert_eq!(
            stable_virtual_row_range(viewport_before_boundary, row_stride, total_rows),
            2_023..2_034
        );
        assert_eq!(
            stable_virtual_row_range(viewport_after_boundary, row_stride, total_rows),
            2_023..2_034
        );
    }

    #[test]
    fn stale_page_texture_keeps_its_size_and_follows_the_body_alignment() {
        let page_rect = Rect::from_min_size(Pos2::new(256.0, 48.0), Vec2::new(944.0, 700.0));
        let previous_texture_size = Vec2::new(1_200.0, 700.0);

        let texture = ReaderPageTexture {
            id: TextureId::User(1),
            size: previous_texture_size,
            content_left: 200.0,
        };
        let destination = texture.destination(page_rect, 72.0);

        assert!((destination.left() - (page_rect.left() - 128.0)).abs() < 0.01);
        assert!((destination.top() - page_rect.top()).abs() < 0.01);
        assert!((destination.width() - previous_texture_size.x).abs() < 0.01);
        assert!((destination.height() - previous_texture_size.y).abs() < 0.01);
    }

    #[test]
    fn side_panel_widths_leave_room_for_reader_content() {
        assert_eq!(
            constrained_panel_widths(1_200.0, SIDEBAR_WIDTH, ASSISTANT_WIDTH, true, true),
            (SIDEBAR_WIDTH, ASSISTANT_WIDTH)
        );
        assert_eq!(
            constrained_panel_widths(740.0, SIDEBAR_MAX_WIDTH, ASSISTANT_MAX_WIDTH, true, true,),
            (SIDEBAR_MIN_WIDTH, ASSISTANT_MIN_WIDTH)
        );
        assert_eq!(
            constrained_panel_widths(720.0, SIDEBAR_MAX_WIDTH, ASSISTANT_MAX_WIDTH, false, true,),
            (SIDEBAR_MAX_WIDTH, 520.0)
        );
    }

    #[test]
    fn narrowing_and_widening_the_window_restores_the_preferred_sidebar_width() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Classic;
        reader.ui.sidebar_open = true;
        reader.ui.sidebar_pinned = true;
        reader.ui.sidebar_motion = super::super::Motion::settled(1.0);
        reader.ui.sidebar_width = 300.0;
        let ctx = egui::Context::default();
        let mut widths = Vec::new();
        for width in [1200.0, 340.0, 1200.0] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 700.0))),
                    ..Default::default()
                },
                |ui| {
                    reader.show_side_panels(ui);
                },
            );
            output.textures_delta.clear();
            widths.push(reader.ui.sidebar_display_width);
            assert_eq!(reader.ui.sidebar_width, 300.0);
        }
        assert_eq!(widths[0], 300.0);
        assert!(widths[1] < 300.0);
        assert_eq!(widths[2], 300.0);
    }

    #[test]
    fn retained_body_tracks_the_new_center_without_rescaling_glyphs() {
        let style = rebook_layout::ReaderStyle {
            spread: rebook_layout::SpreadMode::Single,
            ..Default::default()
        };
        let texture = ReaderPageTexture {
            id: TextureId::User(1),
            size: Vec2::new(1200.0, 700.0),
            content_left: reading_content_left(1200.0, &style),
        };
        for width in [1200.0, 1280.0, 1400.0, 1280.0, 1200.0] {
            let canvas = Rect::from_min_size(Pos2::new(256.0, 48.0), Vec2::new(width, 700.0));
            let left = reading_content_left(width, &style);
            let image = texture.destination(canvas, left);
            assert_eq!(image.size(), texture.size);
            assert!((image.left() + texture.content_left - canvas.left() - left).abs() < 0.01);
        }
    }

    #[test]
    fn double_column_preview_has_no_breakpoint_jumps_during_a_drag() {
        let style = rebook_layout::ReaderStyle::default();
        assert_eq!(style.spread, SpreadMode::Double);
        let mut previous = resize_preview_left(700.0, 1200.0, &style);
        for width in (702..=1400).step_by(2) {
            let next = resize_preview_left(width as f32, 1200.0, &style);
            assert!(
                (0.0..=1.01).contains(&(next - previous)),
                "preview jumped at width={width}"
            );
            previous = next;
        }
    }

    #[test]
    fn surrounding_dim_keeps_images_clear_without_a_focus_border() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        let index = reader
            .focus_units
            .iter()
            .position(|unit| unit.is_image)
            .unwrap();
        reader.select_focus_unit(index);
        reader.scroll_viewport = Some(super::super::ScrollViewportState {
            size: Vec2::new(800.0, 600.0),
            offset_y: reader.focus_units[index].rect.top() + reader.scroll_content_padding(600.0)
                - 100.0,
        });
        let page = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
        let ctx = egui::Context::default();
        for style in [
            crate::preferences::FocusStyle::BackgroundHighlight,
            crate::preferences::FocusStyle::SurroundingDim,
        ] {
            reader.focus_style = style;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(page),
                    ..Default::default()
                },
                |_| {
                    reader.selected_image_overlay(&ctx, page);
                },
            );
            let border = output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(rect) if rect.stroke.width == 2.0 && rect.stroke.color == palette().accent
            ));
            assert_eq!(
                border,
                style == crate::preferences::FocusStyle::BackgroundHighlight
            );
            output.textures_delta.clear();
        }
    }

    #[test]
    fn closing_image_preview_restores_focus_border_for_escape_and_backdrop() {
        for escape in [true, false] {
            let (mut reader, _, _) = super::super::semantic_layout::tests::fixture();
            let layout = reader.current_scroll_layout().unwrap();
            reader.rebuild_focus_units(&layout);
            let index = reader
                .focus_units
                .iter()
                .position(|unit| unit.is_image)
                .unwrap();
            reader.select_focus_unit(index);
            let selected = reader.selected_image.as_ref().unwrap();
            let bounds = selected.bounds;
            let position = selected.position;
            let pixels = selected.color_image();
            let target_offset = reader.focus_target_offset;
            let ctx = egui::Context::default();
            reader.open_color_image_preview(&ctx, pixels, "focus-preview-regression");
            assert!(reader.selected_image.is_none());

            let mut frame = |events| {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        reader.keyboard_shortcuts(ui.ctx(), false);
                        reader.image_preview_overlay(ui.ctx());
                    },
                );
                output.textures_delta.clear();
            };
            frame(vec![]);
            frame(vec![]);
            if escape {
                frame(vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]);
            } else {
                let pos = Pos2::new(10.0, 10.0);
                for pressed in [true, false] {
                    frame(vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                }
            }
            let now = ctx.input(|i| i.time);
            let mut output = ctx.run_ui(egui::RawInput { time: Some(now + 0.2), ..Default::default() }, |ui| reader.image_preview_overlay(ui.ctx()));
            output.textures_delta.clear();
            assert!(reader.image_preview.is_none(), "preview must close");
            assert_eq!(reader.focus_unit_index, index);
            assert_eq!(reader.focus_target_offset, target_offset);
            let restored = reader
                .selected_image
                .as_ref()
                .expect("focus border restored");
            assert_eq!(restored.bounds, bounds);
            assert_eq!(restored.position, position);
            assert!(restored.scroll_mode);
        }
    }

    #[test]
    fn image_preview_zoom_is_bounded_and_pan_stays_within_visible_edges() {
        assert!(
            (zoom_from_wheel(IMAGE_PREVIEW_MAX_ZOOM, 240.0) - IMAGE_PREVIEW_MAX_ZOOM).abs()
                < f32::EPSILON
        );
        assert!(
            (zoom_from_wheel(IMAGE_PREVIEW_MIN_ZOOM, -240.0) - IMAGE_PREVIEW_MIN_ZOOM).abs()
                < f32::EPSILON
        );
        assert_eq!(
            clamp_preview_pan(
                Vec2::new(500.0, -500.0),
                Vec2::new(1_200.0, 900.0),
                Vec2::new(800.0, 700.0),
            ),
            Vec2::new(200.0, -100.0)
        );
        assert_eq!(
            clamp_preview_pan(
                Vec2::new(20.0, 20.0),
                Vec2::new(400.0, 300.0),
                Vec2::new(800.0, 700.0),
            ),
            Vec2::new(20.0, 20.0)
        );
        assert_eq!(
            clamp_preview_pan(
                Vec2::new(500.0, -500.0),
                Vec2::new(400.0, 300.0),
                Vec2::new(800.0, 700.0),
            ),
            Vec2::new(200.0, -200.0)
        );
    }

    #[test]
    fn focus_footnote_wheel_uses_one_raw_event_without_replaying_its_smooth_tail() {
        let ctx = egui::Context::default();
        let mut navigation = super::super::footnote_navigation::Navigation::default();
        navigation.synchronize(
            (0..4)
                .map(|i| super::super::footnote_navigation::Row {
                    key: egui::Id::unique(i),
                    top: i as f32 * 50.0,
                    height: 40.0,
                })
                .collect(),
            300.0,
            190.0,
        );
        let mut saw_smooth_tail = false;
        for frame in 0..60 {
            let events = if frame == 0 || frame == 40 {
                vec![egui::Event::MouseWheel {
                    source: egui::MouseWheelSource::Unknown,
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(0.0, -3.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                }]
            } else {
                vec![]
            };
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    time: Some(frame as f64 / 60.0),
                    ..Default::default()
                },
                |_| {
                    let delta = ctx.input(|input| {
                        if frame > 0 && frame < 40 && input.smooth_scroll_delta.y != 0.0 {
                            saw_smooth_tail = true;
                        }
                        footnote_wheel_delta(input)
                    });
                    // No cooldown: the regression must be fixed by input ownership,
                    // even when enough time has passed for another navigation action.
                    navigation.wheel(delta, WHEEL_PAGE_THRESHOLD, Duration::ZERO);
                },
            );
            output.textures_delta.clear();
            assert_eq!(navigation.index(), if frame < 40 { 1 } else { 2 });
        }
        assert!(
            saw_smooth_tail,
            "the fixture must exercise egui's multi-frame smoothing"
        );
    }

    #[test]
    fn focus_footnote_copy_follows_active_entry_and_configured_shortcut() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        reader.focus_unit_index = 0;
        let owner = reader.focus_units[0].range.clone();
        // A citation precedes a footnote in the source; popup navigation and
        // clipboard routing must retain that same order.
        reader.focus_units[0].footnotes = vec![
            super::super::FocusFootnote {
                stable_id: Some(egui::Id::unique("citation")),
                owner: None,
                number: 2,
                citation: Some((owner.clone(), 2)),
                text: "(Citation text)".into(),
            },
            super::super::FocusFootnote {
                stable_id: Some(egui::Id::unique("note")),
                owner: Some(owner.clone()),
                number: 1,
                citation: None,
                text: "  Footnote text  ".into(),
            },
        ];
        reader.ui.focus_footnotes_visible = true;
        let ctx = egui::Context::default();
        assert_eq!(reader.active_popup_footnote_text(&ctx), Some("Citation text"));
        reader.citation_popup_target = Some((owner.clone(), 2));
        let render = |reader: &mut DesktopReader, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0))),
                    ..Default::default()
                },
                |_| {
                    reader.copy_shortcut(&ctx, false);
                    reader.keyboard_shortcuts(&ctx, false);
                    reader.focus_footnote_overlay(
                        &ctx,
                        Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 900.0)),
                    );
                },
            );
            output.textures_delta.clear();
            output
        };
        render(&mut reader, vec![]);
        let copied = |output: &egui::FullOutput| {
            output
                .platform_output
                .commands
                .iter()
                .filter_map(|command| {
                    if let egui::OutputCommand::CopyText(text) = command {
                        Some(text.clone())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            copied(&render(&mut reader, vec![egui::Event::Copy])),
            ["Citation text"]
        );
        render(
            &mut reader,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(reader.active_footnote_reference, Some((owner, 0x2000_0001)));
        let custom_copy_shortcut = egui::KeyboardShortcut::new(
            egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            egui::Key::C,
        );
        reader.shortcuts.copy = custom_copy_shortcut.into();
        let custom_copy = egui::Event::Key {
            key: egui::Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: custom_copy_shortcut.modifiers,
        };
        assert_eq!(
            copied(&render(&mut reader, vec![custom_copy])),
            ["Footnote text"]
        );
        assert!(copied(&render(&mut reader, vec![egui::Event::Copy])).is_empty());
        let unit = reader.focus_unit_index;
        assert_eq!(unit, 0, "popup navigation must not move the body");
    }

    #[test]
    fn copy_shortcut_consumes_the_high_level_egui_copy_event() {
        let mut events = vec![
            egui::Event::Text("keep".into()),
            egui::Event::Copy,
            egui::Event::Text("also keep".into()),
        ];

        assert!(consume_copy_event(&mut events));
        assert_eq!(
            events,
            vec![
                egui::Event::Text("keep".into()),
                egui::Event::Text("also keep".into()),
            ]
        );
        assert!(!consume_copy_event(&mut events));
    }

    #[test]
    fn focus_copy_uses_the_current_text_when_the_reader_body_is_active() {
        assert_eq!(
            focus_unit_copy_text(true, false, false, Some("  current paragraph  ")),
            Some("current paragraph")
        );
        assert_eq!(focus_unit_copy_text(true, false, false, Some("  ")), None);
    }

    #[test]
    fn focus_copy_does_not_override_text_editing_or_inactive_reader_shortcuts() {
        assert_eq!(
            focus_unit_copy_text(true, true, false, Some("current paragraph")),
            None
        );
        assert_eq!(
            focus_unit_copy_text(false, false, false, Some("current paragraph")),
            None
        );
        assert_eq!(
            focus_unit_copy_text(true, false, true, Some("image description")),
            None
        );
    }

    #[test]
    fn selected_reader_image_keeps_original_pixels_and_display_bounds() {
        let image = ReaderImage {
            source: None,
            origin: None,
            formula: None,
            position: rebook_reader::ReaderPosition {
                section_index: 2,
                segment_index: 3,
                page_index: 4,
            },
            x: 24.0,
            y: 36.0,
            display_width: 120.0,
            display_height: 80.0,
            width: 2,
            height: 1,
            pixels: std::sync::Arc::from([255, 0, 0, 255, 0, 255, 0, 255]),
        };

        let selected = SelectedImage::from_reader_image(&image, true).expect("valid image");

        assert_eq!(selected.color_image().size, [2, 1]);
        assert_eq!(selected.bounds.min, Pos2::new(24.0, 36.0));
        assert_eq!(selected.bounds.size(), Vec2::new(120.0, 80.0));
        assert!(selected.scroll_mode);
    }

    #[test]
    fn selected_image_border_stays_below_foreground_modals() {
        assert_eq!(selected_image_layer_id().order, egui::Order::Middle);
    }
}

#[cfg(test)]
mod scroll_boundary_tests {
    use super::*;

    #[test]
    fn scroll_boundary_tolerates_the_rounding_residue() {
        let max_offset = 12345.67_f32;
        // The resting offset can trail the layout maximum by up to a pixel of
        // ScrollArea rounding; MOTION_EPSILON (0.001) rejected every residue.
        assert!(scroll_at_boundary(
            PageDirection::Next,
            max_offset,
            max_offset
        ));
        assert!(scroll_at_boundary(
            PageDirection::Next,
            max_offset - 1.0,
            max_offset
        ));
        assert!(!scroll_at_boundary(
            PageDirection::Next,
            max_offset - 3.0,
            max_offset
        ));
        assert!(scroll_at_boundary(PageDirection::Previous, 0.0, max_offset));
        assert!(scroll_at_boundary(PageDirection::Previous, 1.5, max_offset));
        assert!(!scroll_at_boundary(
            PageDirection::Previous,
            4.0,
            max_offset
        ));
    }

    #[test]
    fn scroll_area_resting_offset_reaches_the_boundary() {
        let content_height = 12345.67_f32;
        for pixels_per_point in [1.0_f32, 1.25, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(pixels_per_point);
            let mut offset = 0.0_f32;
            let mut max_offset = 0.0_f32;
            let mut settled_frames = 0_u32;
            for frame in 0..120 {
                let delta: f32 = if frame == 0 { 0.0 } else { -900.0 };
                let mut next_offset = offset;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0))),
                        ..Default::default()
                    },
                    |root| {
                        egui::CentralPanel::default().show(root, |ui| {
                            let size = Vec2::new(
                                ui.available_width(),
                                ui.available_height().max(1.0),
                            );
                            ui.scope(|ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("reader-section-scroll")
                                    .max_height(size.y)
                                    .auto_shrink([false, false])
                                    .show_viewport(ui, |ui, viewport| {
                                        let visible_rect = ui.clip_rect();
                                        let viewport_size =
                                            Vec2::new(viewport.width(), visible_rect.height());
                                        ui.set_width(viewport_size.x);
                                        ui.set_height(content_height.max(viewport_size.y));
                                        if delta.abs() > f32::EPSILON {
                                            ui.scroll_with_delta_animation(
                                                Vec2::new(0.0, delta),
                                                egui::style::ScrollAnimation::none(),
                                            );
                                        }
                                        next_offset = viewport.min.y;
                                        max_offset = (content_height - viewport_size.y).max(0.0);
                                    });
                            });
                        });
                    },
                );
                output.textures_delta.clear();
                if (next_offset - offset).abs() < 0.5 {
                    settled_frames += 1;
                } else {
                    settled_frames = 0;
                }
                offset = next_offset;
                if settled_frames >= 5 {
                    break;
                }
            }
            assert_eq!(
                settled_frames, 5,
                "scroll must rest at the end (ppp={pixels_per_point}, offset={offset})"
            );
            eprintln!(
                "ppp={pixels_per_point} offset={offset} max={max_offset} residue={}",
                max_offset - offset
            );
            assert!(
                scroll_at_boundary(PageDirection::Next, offset, max_offset),
                "resting offset {offset} vs layout maximum {max_offset}, residue {} px (ppp={pixels_per_point})",
                max_offset - offset
            );
        }
    }
}

#[cfg(test)]
mod formula_note_shortcut_tests {
    #[test]
    fn body_alt_embeds_cached_notes_in_zero_length_formula_image() {
        assert_body_notes(false);
        assert_body_notes(true);
    }

    fn assert_body_notes(inline: bool) {
        use rebook_publication::{Block, ImageFormula};
        let (_, initial, _) = crate::reader::semantic_layout::tests::fixture();
        let mut blocks = initial.blocks;
        let latex = r"\mathrm{GPC}=\frac{|I S_{\varnothing}|}{|T|}.";
        let Block::Image(image) = &mut blocks[2] else { panic!() };
        image.formula = Some(ImageFormula { latex: latex.into(), equation_number: Some("3.7".into()) });
        image.formula_image = true;
        let mut origin = image.source.clone().unwrap();
        assert_eq!(origin.start, origin.end);
        if inline {
            let image = image.clone();
            origin.start.node = "equation-parent".into();
            origin.end.node = "equation-parent".into();
            let Block::Text(mut text) = blocks[1].clone() else { panic!() };
            text.source = Some(origin.clone());
            text.content = vec![rebook_publication::Inline::Image(Box::new(rebook_publication::InlineImageRun {
                image, size_scale:1.0, intrinsic_sizing:false, presentation:false,
                vertical_align:rebook_publication::InlineImageAlignment::Middle,
            })), rebook_publication::Inline::Text(rebook_publication::TextRun {
                text:" (3.7)".into(), style:Default::default(), link:None,
            })];
            blocks[2] = Block::Text(text);
        }
        let (mut reader, original, _) = crate::reader::semantic_layout::tests::fixture_with_blocks(blocks);
        let recognition = serde_json::from_value(serde_json::json!({
            "fingerprint":crate::plugins::semantic_layout::fingerprint(&original),
            "annotations":[{"FormulaNotes":{"source":origin,"latex":latex,"language":"简体中文",
                "notes":[{"symbol":"\\mathrm{GPC}","meaning":"每字符手势数","unit":"","evidence":"","known":false},
                {"symbol":"|I S_{\\varnothing}|","meaning":"输入流长度/手势数","unit":"","evidence":"","known":false},
                {"symbol":"|T|","meaning":"转录字符串中的字符数","unit":"","evidence":"","known":false}]}}],"skipped_groups":0
        })).unwrap();
        assert!(reader.semantic_source.install(0, recognition));
        let layout = reader.current_scroll_layout().unwrap();
        reader.rebuild_focus_units(&layout);
        let index = reader.focus_units.iter().position(|unit| unit.range.start.node == origin.start.node
            || unit.paint_ranges.iter().any(|range| range.start.node == origin.start.node)).unwrap();
        reader.select_focus_unit(index);
        let ctx = egui::Context::default();
        let tap = || vec![
            egui::Event::Key { key:egui::Key::AltLeft, physical_key:None, pressed:true, repeat:false, modifiers:egui::Modifiers::ALT },
            egui::Event::Key { key:egui::Key::AltLeft, physical_key:None, pressed:false, repeat:false, modifiers:egui::Modifiers::NONE }];
        let mut heights = Vec::new();
        for expected in [3, 0] {
            ctx.run_ui(egui::RawInput { events:tap(), ..Default::default() }, |_| reader.keyboard_shortcuts(&ctx, false))
                .drop_without_applying_deltas();
            assert_eq!(reader.source.visible_formula_notes(&origin, latex).len(), expected);
            assert!(!reader.ui.focus_footnotes_visible, "formula notes belong inside the image");
            assert!(reader.image_preview.is_none());
            let section = reader.source.parse_section(0).unwrap();
            let mut style = reader.reader.style();
            style.typesetting.mode = rebook_layout::TypesettingMode::Unified;
            style.spread = rebook_layout::SpreadMode::Single;
            let mut after = section.blocks[1].clone();
            if let Block::Text(text) = &mut after { text.content = vec![rebook_publication::Inline::Text(rebook_publication::TextRun {
                text:"Following paragraph".into(), style:Default::default(), link:None })]; }
            let layout = rebook_layout::LayoutEngine::new().layout_blocks(reader.source.as_ref(),
                &[section.blocks[2].clone(), after], rebook_layout::LayoutViewport::new(800, 1600).unwrap(), &style).unwrap();
            let page = &layout.pages[0];
            let image = page.items.iter().find_map(|item| if let rebook_layout::PageItem::Image(image) = item { Some(image) } else { None }).unwrap();
            heights.push(image.height);
            let after = page.items.iter().find_map(|item| if let rebook_layout::PageItem::Text(text) = item { Some(text) } else { None }).unwrap();
            assert!(after.origin_y + after.layout.get(after.lines.start).unwrap().metrics().block_min_coord >= image.y + image.height,
                "embedded notes must reserve space before the next paragraph");
        }
        assert!(heights[0] > heights[1] + 60.0, "the actual formula image must expand and collapse");
    }

    #[test]
    fn formula_preview_reuses_footnote_binding_without_toggling_underlying_popup() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        let ctx = egui::Context::default();
        let mut preview = crate::ui::image_preview::ImagePreview::new(
            &ctx,
            egui::ColorImage::filled([4, 4], egui::Color32::WHITE),
            "notes-shortcut",
        );
        preview.copy_text = Some("T/S".into());
        preview.formula_notes = vec![serde_json::from_value(serde_json::json!({
            "symbol":"T", "meaning":"最终字符串", "unit":"", "evidence":"", "known":false,
        })).unwrap()];
        assert!(!preview.notes_open);
        reader.image_preview = Some(preview);
        reader.ui.focus_footnotes_visible = true;
        let event = |key, pressed, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        let mut frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |_| reader.keyboard_shortcuts(&ctx, false),
            )
            .drop_without_applying_deltas();
            assert!(
                reader.ui.focus_footnotes_visible,
                "preview action must not close its parent footnote popup"
            );
            reader.image_preview.as_ref().unwrap().notes_open
        };
        let tap = || {
            vec![
                event(egui::Key::AltLeft, true, egui::Modifiers::ALT),
                event(egui::Key::AltLeft, false, egui::Modifiers::NONE),
            ]
        };
        assert!(frame(tap()));
        assert!(frame(vec![]));
        assert!(!frame(tap()));
        assert!(!frame(vec![
            event(egui::Key::AltLeft, true, egui::Modifiers::ALT),
            event(egui::Key::A, true, egui::Modifiers::ALT),
            event(egui::Key::AltLeft, false, egui::Modifiers::NONE)
        ]));
        reader.shortcuts.focus_footnotes =
            egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::F8).into();
        ctx.run_ui(
            egui::RawInput {
                events: vec![event(egui::Key::F8, true, egui::Modifiers::NONE)],
                ..Default::default()
            },
            |_| reader.keyboard_shortcuts(&ctx, false),
        )
        .drop_without_applying_deltas();
        assert!(reader.image_preview.as_ref().unwrap().notes_open);
        assert!(reader.ui.focus_footnotes_visible);
    }
}

#[cfg(test)]
mod edge_gradient_tests {
    use super::*;

    #[test]
    fn gradient_stays_inside_the_header_and_uses_the_existing_visibility_motion() {
        let ctx = egui::Context::default();
        let header = Rect::from_min_size(Pos2::new(12.0, 18.0), Vec2::new(320.0, TOOLBAR_HEIGHT));
        for paper in [Color32::from_rgb(250, 248, 243), Color32::from_rgb(24, 26, 28)] {
            for visibility in [0.0, 0.5, 1.0] {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    ..Default::default()
                }, |ui| {
                    let before = ui.max_rect();
                    paint_reader_header(ui.painter(), header, paper, chrome::header_opacity(visibility), true);
                    assert_eq!(ui.max_rect(), before, "Painting must not reserve extra height");
                });
                let meshes = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) if shape.clip_rect == header => Some((shape.clip_rect, mesh)), _ => None,
                }).collect::<Vec<_>>();
                if visibility == 1.0 {
                    assert!(meshes.is_empty());
                    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Rect(rect) if rect.rect == header && rect.fill == paper)));
                } else {
                    let (clip, mesh) = meshes.iter().find(|(_, mesh)| mesh.vertices.len() == 4).unwrap();
                    assert_eq!(*clip, header);
                    assert_eq!(mesh.vertices[0].pos.y, header.bottom() - HEADER_EDGE_FADE_HEIGHT);
                    assert_eq!(mesh.vertices[2].pos.y, header.bottom());
                    assert!(mesh.vertices.iter().all(|v| header.contains(v.pos)));
                    assert_eq!(mesh.vertices[0].color, paper);
                    let bottom_alpha = mesh.vertices[2].color.a();
                    if visibility == 0.0 { assert_eq!(bottom_alpha, 0); }
                    else { assert!(bottom_alpha > 0 && bottom_alpha < paper.a()); }
                }
                output.textures_delta.clear();
            }
        }
    }

    #[test]
    fn paginated_header_is_solid_and_only_a_visible_header_casts_a_shadow() {
        let ctx = egui::Context::default();
        let header = Rect::from_min_size(Pos2::new(40.0, 0.0), Vec2::new(400.0, TOOLBAR_HEIGHT));
        for paper in [Color32::WHITE, Color32::BLACK] {
            for scroll in [false, true] {
                for opacity in [0.0, 0.5, 1.0] {
                    let mut output = ctx.run_ui(Default::default(), |ui| {
                        paint_reader_header(ui.painter(), header, paper, opacity, scroll);
                    });
                    output.textures_delta.clear();
                    if !scroll {
                        assert!(output.shapes.iter().any(|s| matches!(&s.shape,
                            egui::Shape::Rect(r) if r.rect == header && r.fill == paper)));
                        assert!(!output.shapes.iter().any(|s| matches!(&s.shape,
                            egui::Shape::Mesh(m) if m.calc_bounds().top() < header.bottom())));
                    }
                    let shadow = output.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Mesh(m) if m.calc_bounds().top() == header.bottom() => {
                            assert!(s.clip_rect.contains_rect(m.calc_bounds()));
                            Some(m)
                        }
                        _ => None,
                    });
                    if opacity == 0.0 {
                        assert!(shadow.is_none());
                    } else {
                        let shadow = shadow.unwrap();
                        assert_eq!(shadow.calc_bounds().x_range(), header.x_range());
                        assert_eq!(shadow.calc_bounds().height(), 6.0);
                        let alpha = if paper == Color32::WHITE { 20.0 } else { 38.0 };
                        assert_eq!(shadow.vertices[0].color.a(), (alpha * opacity) as u8);
                        assert_eq!(shadow.vertices[2].color.a(), 0);
                    }
                }
            }
        }
    }

    #[test]
    fn pinned_sidebar_toggle_only_has_a_target_while_the_toolbar_is_visible() {
        let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
        reader.reading_mode = crate::preferences::ReadingMode::Classic;
        reader.ui.sidebar_pinned = true;
        reader.ui.sidebar_open = true;
        let ctx = egui::Context::default();
        let page = Rect::from_min_max(Pos2::new(260.0, 44.0), Pos2::new(1200.0, 800.0));
        let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("reader-left-sidebar-toggle"));
        for (visibility, overlay, shown) in [
            (1.0, ReaderOverlay::None, true),
            (0.0, ReaderOverlay::None, false),
            (0.0, ReaderOverlay::TextSettings, true),
            (0.0, ReaderOverlay::None, false),
            (1.0, ReaderOverlay::None, true),
        ] {
            reader.ui.toolbar_motion = super::super::Motion::settled(visibility);
            reader.ui.overlay = overlay;
            for _ in 0..2 {
                ctx.run_ui(Default::default(), |_| {
                    reader.header_sidebar_toggles(&ctx, page, 1.0);
                }).drop_without_applying_deltas();
            }
            assert_eq!(ctx.memory(|m| m.areas().is_visible(&layer)), shown);
            assert!(reader.ui.sidebar_open);
        }
    }

    #[test]
    fn canvas_inset_depends_only_on_the_effective_spread_and_never_on_hover() {
        use crate::preferences::{ReadingMode, layout::ReadingLayout};
        for (mode, spread, inset) in [
            (ReadingMode::Focus, SpreadMode::Double, 28.0),
            (ReadingMode::Classic, SpreadMode::Scroll, 28.0),
            (ReadingMode::Classic, SpreadMode::Single, 44.0),
            (ReadingMode::Classic, SpreadMode::Double, 44.0),
        ] {
            let (mut reader, _, _) = crate::reader::semantic_layout::tests::fixture();
            reader.reading_mode = mode;
            let layout = ReadingLayout { mode, spread };
            let mut style = reader.reader.style();
            layout.apply(&mut style, &reader.configured_typesetting);
            reader.reader.set_style(style).unwrap();
            reader.ui.sidebar_open = false;
            reader.ui.sidebar_pinned = false;
            reader.ui.sidebar_motion = super::super::Motion::settled(0.0);
            let ctx = egui::Context::default();
            let mut previous = None;
            for visibility in [0.0, 1.0, 0.5, 0.0] {
                reader.ui.toolbar_motion = super::super::Motion::settled(visibility);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                    ..Default::default()
                }, |ui| {
                    let opening = crate::reader::open_viewport(ui, layout.effective_spread());
                    let plan = reader.ui(ui, None, false);
                    assert_eq!(plan.rect.top(), inset);
                    assert_eq!(plan.rect.bottom(), 800.0);
                    assert_eq!(plan.rect.height(), opening.height as f32);
                    let state = (plan.rect, reader.semantic_layout.pending_viewport, reader.semantic_layout.viewport_reflow_at);
                    if let Some(before) = previous { assert_eq!(state, before); }
                    previous = Some(state);
                });
                output.textures_delta.clear();
            }
        }
    }
}
