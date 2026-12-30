mod action_tip;
pub(crate) use action_tip::{ActionTip, ActionTipExt};
mod dialog_button;
pub(crate) use dialog_button::{
    dialog_action_button, dialog_actions, dialog_danger_button, dialog_submit_button, settings_action_button,
    wide_primary_button,
};
mod http_loader;
pub(crate) mod formula_notes;
pub(crate) mod image_preview;
mod icons;
mod interface_fonts;
pub(crate) use interface_fonts::{
    InterfaceWeight, available_interface_font_families, resources_changed as font_resources_changed,
};
mod loading_spinner;
pub(crate) mod selector;
mod svg_loader;
#[cfg(test)]
mod text_edit_tests;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use egui::emath::GuiRounding;
use egui::{
    Align2, Color32, ColorImage, CornerRadius, Rect, Response, RichText, Sense, Stroke, TextStyle,
    Ui, Vec2, WidgetInfo, Role,
};

pub(crate) use interface_fonts::resolve as resolve_interface_font_fallbacks;

pub(crate) use icons::{Icon, IconWidget, paint_icon};
pub(crate) use loading_spinner::{LoadingSpinner, request_repaint_in};

use crate::preferences::{
    AppLanguage, AppTheme, DEFAULT_INTERFACE_FONT_SIZE, InterfaceTypography,
};

/// Space available to page overlays, excluding the caption row.
pub(crate) fn overlay_rect(ctx: &egui::Context) -> Rect {
    crate::app::window_chrome::body_rect(ctx)
}

pub(crate) fn modal_area(ctx: &egui::Context, id: egui::Id) -> egui::Area {
    egui::Modal::default_area(id)
        // Callers control backdrop opacity explicitly; avoid an additional Area fade.
        .fade_in(false)
        .anchor(
            Align2::CENTER_CENTER,
            overlay_rect(ctx).center() - ctx.content_rect().center(),
        )
        // Modal uses this boundary to clip its full-window backdrop as well as its content.
        // Keep positioning centered in the body, but allow the backdrop to reach the caption.
        .constrain_to(ctx.content_rect())
}

/// Full-window modal with matching dimming for caption controls painted above it.
pub(crate) fn modal(ctx: &egui::Context, id: egui::Id, opacity: f32) -> egui::Modal {
    let opacity = opacity.clamp(0.0, 1.0);
    crate::app::window_chrome::dim_controls(ctx, opacity);
    egui::Modal::new(id)
        .area(modal_area(ctx, id))
        .backdrop_color(Color32::BLACK.gamma_multiply(opacity))
}

const EGUI_BASE_FONT_SIZE: f32 = 13.0;
const EGUI_BASE_EXTRA_TEXT_LINE_SPACING: f32 = 1.0;
const TOAST_MAX_WIDTH: f32 = 400.0;
const TOAST_MIN_WIDTH: f32 = 96.0;
const TOAST_SCREEN_MARGIN: f32 = 48.0;
const TOAST_HORIZONTAL_PADDING: f32 = 28.0;
const TOAST_ICON_SIZE: f32 = 18.0;
const TOAST_ITEM_SPACING: f32 = 10.0;
const TOAST_CLOSE_SIZE: f32 = 28.0;
const TOAST_ACTIONS_MIN_WIDTH: f32 = 182.0;
static INTERFACE_FONT_SIZE_BITS: AtomicU32 = AtomicU32::new(DEFAULT_INTERFACE_FONT_SIZE.to_bits());

#[derive(Clone, Copy)]
pub(crate) enum ToastKind {
    Neutral,
    Success,
    Error,
}

/// Theme-dependent color set. Chrome reads colors through `palette()` so a
/// saved theme switch recolors the whole app without threading state through
/// every view.
#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub(crate) dark: bool,
    pub(crate) background: Color32,
    pub(crate) sidebar: Color32,
    pub(crate) icon: Color32,
    pub(crate) accent_text: Color32,
    pub(crate) surface: Color32,
    pub(crate) surface_muted: Color32,
    pub(crate) text: Color32,
    pub(crate) muted: Color32,
    pub(crate) border: Color32,
    /// Charts, outlines, and small indicators on neutral surfaces.
    pub(crate) accent: Color32,
    /// Switch tracks and slider thumbs, which do not carry text.
    pub(crate) control_active: Color32,
    /// Filled badges and shortcut capture have a paired foreground.
    pub(crate) accent_solid: Color32,
    pub(crate) on_accent: Color32,
    pub(crate) accent_soft: Color32,
    pub(crate) hovered_fill: Color32,
    pub(crate) hovered_weak_fill: Color32,
    pub(crate) hovered_stroke: Color32,
    pub(crate) active_fill: Color32,
    pub(crate) active_weak_fill: Color32,
    pub(crate) open_fill: Color32,
    pub(crate) selection_fill: Color32,
    pub(crate) error: Color32,
    pub(crate) error_fill: Color32,
    pub(crate) error_stroke: Color32,
    pub(crate) error_text: Color32,
    pub(crate) card_fill: Color32,
    pub(crate) accent_border: Color32,
    pub(crate) pill_fill: Color32,
    pub(crate) pill_stroke: Color32,
}

impl Palette {
    fn light() -> Self {
        let control_active = Color32::from_rgb(7, 193, 96);
        Self {
            dark: false,
            background: Color32::from_rgb(255, 255, 255),
            surface: Color32::from_rgb(255, 255, 255),
            surface_muted: Color32::from_rgb(243, 243, 244),
            text: Color32::from_rgb(37, 37, 37),
            muted: Color32::from_rgb(108, 108, 108),
            border: Color32::from_rgb(232, 232, 232),
            accent: Color32::from_rgb(10, 166, 91),
            control_active,
            accent_solid: Color32::from_rgb(0, 130, 72),
            on_accent: Color32::WHITE,
            accent_soft: Color32::from_rgb(228, 247, 236),
            hovered_fill: Color32::from_rgb(239, 239, 239),
            hovered_weak_fill: Color32::from_rgb(239, 239, 239),
            hovered_stroke: Color32::from_rgb(196, 196, 196),
            active_fill: Color32::from_rgb(225, 225, 225),
            active_weak_fill: Color32::from_rgb(225, 225, 225),
            open_fill: Color32::from_rgb(239, 239, 239),
            selection_fill: control_active.gamma_multiply(64.0 / 255.0),
            error: Color32::from_rgb(180, 55, 55),
            error_fill: Color32::from_rgb(252, 239, 238),
            error_stroke: Color32::from_rgb(226, 180, 176),
            error_text: Color32::from_rgb(151, 54, 50),
            card_fill: Color32::from_rgb(250, 250, 250),
            accent_border: Color32::from_rgb(161, 224, 190),
            pill_fill: Color32::from_rgb(237, 237, 238),
            pill_stroke: Color32::from_rgb(223, 223, 224),
            sidebar: Color32::from_rgb(247, 247, 248),
            icon: Color32::from_rgb(99, 99, 99),
            accent_text: Color32::from_rgb(0, 117, 64),
        }
    }

    fn dark() -> Self {
        let control_active = Color32::from_rgb(37, 199, 120);
        Self {
            dark: true,
            background: Color32::from_rgb(23, 23, 23),
            surface: Color32::from_rgb(44, 44, 44),
            surface_muted: Color32::from_rgb(34, 34, 36),
            text: Color32::from_rgb(242, 242, 242),
            muted: Color32::from_rgb(170, 170, 170),
            border: Color32::from_rgb(64, 64, 64),
            accent: control_active,
            control_active,
            accent_solid: control_active,
            on_accent: Color32::from_rgb(16, 40, 27),
            accent_soft: Color32::from_rgb(25, 60, 42),
            hovered_fill: Color32::from_rgb(54, 54, 56),
            hovered_weak_fill: Color32::from_rgb(54, 54, 56),
            hovered_stroke: Color32::from_rgb(87, 87, 89),
            active_fill: Color32::from_rgb(69, 69, 71),
            active_weak_fill: Color32::from_rgb(69, 69, 71),
            open_fill: Color32::from_rgb(54, 54, 56),
            selection_fill: control_active.gamma_multiply(72.0 / 255.0),
            error: Color32::from_rgb(219, 120, 111),
            error_fill: Color32::from_rgb(64, 40, 38),
            error_stroke: Color32::from_rgb(110, 64, 60),
            error_text: Color32::from_rgb(224, 138, 130),
            card_fill: Color32::from_rgb(48, 48, 50),
            accent_border: Color32::from_rgb(51, 109, 78),
            pill_fill: Color32::from_rgb(52, 52, 54),
            pill_stroke: Color32::from_rgb(68, 68, 70),
            sidebar: Color32::from_rgb(32, 33, 35),
            icon: Color32::from_rgb(182, 182, 182),
            accent_text: Color32::from_rgb(87, 220, 153),
        }
    }
}

static DARK_THEME: AtomicBool = AtomicBool::new(false);
static THEME_PREFERENCE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn set_theme(ctx: &egui::Context, theme: AppTheme) {
    THEME_PREFERENCE.store(theme_preference_value(theme), Ordering::Relaxed);
    ctx.set_theme(egui_theme_preference(theme));
    sync_resolved_theme(ctx);
}

const fn egui_theme_preference(theme: AppTheme) -> egui::ThemePreference {
    match theme {
        AppTheme::System => egui::ThemePreference::System,
        AppTheme::Dark => egui::ThemePreference::Dark,
        AppTheme::Light => egui::ThemePreference::Light,
    }
}

const fn theme_preference_value(theme: AppTheme) -> u8 {
    match theme {
        AppTheme::System => 0,
        AppTheme::Light => 1,
        AppTheme::Dark => 2,
    }
}

pub(crate) fn theme_preference() -> AppTheme {
    match THEME_PREFERENCE.load(Ordering::Relaxed) {
        1 => AppTheme::Light,
        2 => AppTheme::Dark,
        _ => AppTheme::System,
    }
}

pub(crate) fn sync_system_theme(ctx: &egui::Context, preference: AppTheme) -> bool {
    preference == AppTheme::System && sync_resolved_theme(ctx)
}

fn sync_resolved_theme(ctx: &egui::Context) -> bool {
    let dark = ctx.theme() == egui::Theme::Dark;
    DARK_THEME.swap(dark, Ordering::Relaxed) != dark
}

pub(crate) fn set_active_dark(dark: bool) {
    DARK_THEME.store(dark, Ordering::Relaxed);
}

pub(crate) fn theme() -> egui::Theme {
    if DARK_THEME.load(Ordering::Relaxed) {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    }
}

pub(crate) fn palette() -> Palette {
    theme_palette(theme())
}

pub(crate) fn theme_palette(theme: egui::Theme) -> Palette {
    match theme {
        egui::Theme::Light => Palette::light(),
        egui::Theme::Dark => Palette::dark(),
    }
}

pub(crate) fn footnote_link_color() -> Color32 {
    let [r,g,b,a]=rebook_renderer::reference_color(palette().dark);
    Color32::from_rgba_unmultiplied(r,g,b,a)
}

pub(crate) fn background_runtime(ctx: &egui::Context) -> tokio::runtime::Handle {
    ctx.data(|data| data.get_temp(egui::Id::unique("desktop-runtime")))
        .expect("desktop UI configured before dispatch")
}

pub(crate) fn configure(
    ctx: &egui::Context,
    interface_typography: &InterfaceTypography,
    monospace_family: &str,
    language: AppLanguage,
    runtime: &tokio::runtime::Handle,
) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("desktop-runtime"), runtime.clone()));
    egui_extras::install_image_loaders(ctx);
    http_loader::install(ctx, runtime);
    svg_loader::install(ctx);
    // Application state is mutated while building a frame. A single pass keeps
    // keyboard and pointer actions exactly-once; the retained reader layout
    // performs its own explicit invalidation when geometry changes.
    ctx.options_mut(|options| {
        options.max_passes = 1.try_into().expect("one is non-zero");
        options.sync_window_theme = true;
        // Once uploaded, images can be reconstructed from their URI instead of
        // retaining compressed bytes and decoded pixels alongside the texture.
        options.reduce_texture_memory = true;
    });
    configure_tessellation(ctx);
    apply_interface_typography(ctx, interface_typography, monospace_family, language);

    apply_visuals(ctx, &Palette::light());
    ctx.all_styles_mut(|style| {
        // Application chrome should not behave like selectable document text.
        // Reader text selection is handled by the Vello-backed reader itself.
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.4;
        style.interaction.tooltip_grace_time = 0.2;
        // egui 0.36's debug-only rect/id diagnostic has known false positives for
        // right-to-left child layouts and virtualized/animated regions (#8343,
        // #8092), painting bright red boxes into otherwise valid frames.
        #[cfg(debug_assertions)]
        {
            style.debug.warn_if_rect_changes_id = false;
        }
        // The default edge fades look like detached gray bars on a solid sidebar.
        style.spacing.scroll.fade.strength = 0.0;
        // Use the same soft surface/accent palette as the rest of the app. The
        // egui floating preset otherwise paints a dragged handle with the dark
        // foreground color, which looks almost black in the light theme.
        let scroll = &mut style.spacing.scroll;
        scroll.foreground_color = false;
        scroll.bar_width = 8.0;
        scroll.floating_width = 3.0;
        scroll.handle_min_length = 28.0;
        scroll.active_background_opacity = 0.18;
        scroll.interact_background_opacity = 0.32;
        scroll.active_handle_opacity = 0.72;
        scroll.interact_handle_opacity = 0.95;
    });
}

fn configure_tessellation(ctx: &egui::Context) {
    // Snap rectangular geometry to pixels, but retain a one-pixel antialiasing
    // fringe for curved corners. Disabling feathering makes small-radius controls
    // visibly stair-step at 100% Windows DPI.
    ctx.tessellation_options_mut(|options| {
        options.feathering = true;
        options.feathering_size_in_pixels = 1.0;
        options.round_rects_to_pixels = true;
    });
}

pub(crate) fn apply_interface_typography(
    ctx: &egui::Context,
    interface_typography: &InterfaceTypography,
    monospace_family: &str,
    language: AppLanguage,
) {
    let mut interface_typography = interface_typography.clone();
    interface_typography.normalize();
    INTERFACE_FONT_SIZE_BITS.store(interface_typography.font_size.to_bits(), Ordering::Relaxed);
    let extra_text_line_spacing = interface_extra_text_line_spacing(interface_typography.font_size);

    interface_fonts::configure(ctx, &interface_typography, monospace_family, language);

    ctx.all_styles_mut(|style| {
        style.text_styles = egui::style::default_text_styles();
        for font_id in style.text_styles.values_mut() {
            font_id.size = scaled_font_size(font_id.size);
        }
        if let Some(title) = style.text_styles.get_mut(&TextStyle::Heading) {
            title.size = interface_size(18.0);
        }
        style.spacing.extra_text_line_spacing = extra_text_line_spacing;
    });
    ctx.request_repaint();
}

pub(crate) fn scaled_font_size(nominal_size: f32) -> f32 {
    let configured = f32::from_bits(INTERFACE_FONT_SIZE_BITS.load(Ordering::Relaxed));
    nominal_size * configured / EGUI_BASE_FONT_SIZE
}

/// Design sizes are specified at the default desktop body size, whereas
/// egui's built-in styles are specified relative to a 13 point body.
pub(crate) fn interface_size(size: f32) -> f32 {
    size * scaled_font_size(EGUI_BASE_FONT_SIZE) / crate::preferences::DEFAULT_INTERFACE_FONT_SIZE
}

fn interface_extra_text_line_spacing(font_size: f32) -> f32 {
    EGUI_BASE_EXTRA_TEXT_LINE_SPACING * font_size / EGUI_BASE_FONT_SIZE
}

#[cfg(target_os = "windows")]
fn system_ui_font_candidates(language: AppLanguage) -> &'static [&'static str] {
    // CJK UI fonts also contain Latin glyphs. Using the same face for mixed
    // labels avoids egui vertically centering two different fallback metrics.
    match language.resolved() {
        AppLanguage::SimplifiedChinese => &["Microsoft YaHei UI", "Segoe UI"],
        AppLanguage::TraditionalChinese => &["Microsoft JhengHei UI", "Segoe UI"],
        AppLanguage::Japanese => &["Yu Gothic UI", "Meiryo UI", "Segoe UI"],
        _ => &["Segoe UI", "Microsoft YaHei UI"],
    }
}

#[cfg(target_os = "macos")]
fn system_ui_font_candidates(language: AppLanguage) -> &'static [&'static str] {
    match language.resolved() {
        AppLanguage::SimplifiedChinese => &["PingFang SC", ".AppleSystemUIFont", "Helvetica Neue"],
        AppLanguage::TraditionalChinese => &["PingFang TC", ".AppleSystemUIFont", "Helvetica Neue"],
        AppLanguage::Japanese => &["Hiragino Sans", ".AppleSystemUIFont", "Helvetica Neue"],
        _ => &[".AppleSystemUIFont", "PingFang SC", "Helvetica Neue"],
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn system_ui_font_candidates(language: AppLanguage) -> &'static [&'static str] {
    match language.resolved() {
        AppLanguage::SimplifiedChinese => &["Noto Sans CJK SC", "Noto Sans", "DejaVu Sans"],
        AppLanguage::TraditionalChinese => &["Noto Sans CJK TC", "Noto Sans", "DejaVu Sans"],
        AppLanguage::Japanese => &["Noto Sans CJK JP", "Noto Sans", "DejaVu Sans"],
        _ => &["Noto Sans", "Noto Sans CJK SC", "DejaVu Sans"],
    }
}

// Rebuild egui visuals from a palette. Startup applies the light palette;
// a saved theme change re-applies the matching palette and repaints.
pub(crate) fn apply_visuals(ctx: &egui::Context, palette: &Palette) {
    let mut visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = palette.background;
    visuals.window_fill = palette.surface;
    visuals.window_stroke = Stroke::new(1.0, palette.border);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.widgets.noninteractive.fg_stroke.color = palette.text;
    visuals.hyperlink_color = palette.accent_text;
    visuals.text_edit_bg_color = Some(palette.surface);
    visuals.widgets.inactive.bg_fill = palette.surface_muted;
    visuals.widgets.inactive.weak_bg_fill = palette.surface_muted;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.hovered.bg_fill = palette.hovered_fill;
    visuals.widgets.hovered.weak_bg_fill = palette.hovered_weak_fill;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.hovered_stroke);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.expansion = 0.0;
    visuals.widgets.active.bg_fill = palette.active_fill;
    visuals.widgets.active.weak_bg_fill = palette.active_weak_fill;
    // Interaction outlines are painted inside the widget rectangle. Keep them
    // exactly one logical pixel so 100% Windows DPI never rasterizes a half-pixel
    // edge into the dark, fuzzy fringe visible around open selectors.
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.expansion = 0.0;
    visuals.widgets.open.bg_fill = palette.open_fill;
    visuals.widgets.open.weak_bg_fill = palette.open_fill;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.expansion = 0.0;
    visuals.text_cursor.stroke = Stroke::new(1.5, palette.accent);
    visuals.selection.bg_fill = palette.selection_fill;
    // TextEdit uses this for its focus ring and preserves the original glyph colors.
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    ctx.set_visuals(visuals);
}

pub(crate) const fn icon(icon: Icon) -> IconWidget {
    IconWidget::new(icon)
}

/// Show a compact notification that follows its text up to a shared maximum width.
/// Longer messages wrap instead of stretching the notification across the window.
pub(crate) fn show_toast(
    ctx: &egui::Context,
    id: &'static str,
    message: &str,
    kind: ToastKind,
    anchor_offset: Vec2,
    dismissible: bool,
) -> bool {
    show_toast_content(ctx, id, message, kind,
        ToastPresentation { anchor_offset, dismissible, show_icon: true }, None::<fn(&mut Ui)>)
}

/// Actions are laid out from the right edge. Add the primary action first.
pub(crate) fn show_toast_with_actions(
    ctx: &egui::Context,
    id: &'static str,
    message: &str,
    kind: ToastKind,
    anchor_offset: Vec2,
    dismissible: bool,
    actions: impl FnOnce(&mut Ui),
) -> bool {
    show_toast_content(ctx, id, message, kind,
        ToastPresentation { anchor_offset, dismissible, show_icon: false }, Some(actions))
}

struct ToastPresentation {
    anchor_offset: Vec2,
    dismissible: bool,
    show_icon: bool,
}

fn show_toast_content(
    ctx: &egui::Context,
    id: &'static str,
    message: &str,
    kind: ToastKind,
    presentation: ToastPresentation,
    mut actions: Option<impl FnOnce(&mut Ui)>,
) -> bool {
    let ToastPresentation { anchor_offset, dismissible, show_icon } = presentation;
    let palette = palette();
    let (icon_kind, fill, border, foreground) = match kind {
        ToastKind::Neutral => (Icon::Info, palette.surface, palette.border, palette.text),
        ToastKind::Success => (
            Icon::CheckCircle,
            palette.accent_soft,
            palette.accent_border,
            palette.accent_text,
        ),
        ToastKind::Error => (
            Icon::AlertCircle,
            palette.error_fill,
            palette.error_stroke,
            palette.error_text,
        ),
    };
    let font_size = scaled_font_size(13.0);
    let text_width = ctx.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                message.to_owned(),
                egui::FontId::proportional(font_size),
                foreground,
            )
            .size()
            .x
    });
    let close_width = if dismissible {
        TOAST_ITEM_SPACING + TOAST_CLOSE_SIZE
    } else {
        0.0
    };
    let icon_width = if show_icon { TOAST_ICON_SIZE + TOAST_ITEM_SPACING } else { 0.0 };
    let fixed_content_width = icon_width + close_width;
    let available_width = (ctx.content_rect().width() - TOAST_SCREEN_MARGIN).max(1.0);
    let max_width = TOAST_MAX_WIDTH.min(available_width);
    let min_width = if actions.is_some() {
        TOAST_ACTIONS_MIN_WIDTH + close_width
    } else {
        TOAST_MIN_WIDTH
    }
    .min(max_width);
    let width =
        (TOAST_HORIZONTAL_PADDING + fixed_content_width + text_width).clamp(min_width, max_width);
    let label_width = (width - TOAST_HORIZONTAL_PADDING - fixed_content_width).max(1.0);
    let mut dismissed = false;

    egui::Area::new(egui::Id::unique(id))
        .order(egui::Order::Tooltip)
        .anchor(Align2::RIGHT_TOP, anchor_offset)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(fill)
                .stroke(Stroke::new(1.0, border))
                .corner_radius(8)
                .inner_margin(egui::Margin::symmetric(14, 11))
                .show(ui, |ui| {
                    ui.set_width((width - TOAST_HORIZONTAL_PADDING).max(1.0));
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = TOAST_ITEM_SPACING;
                        if show_icon {
                            ui.add(icon(icon_kind).size(TOAST_ICON_SIZE).color(foreground));
                        }
                        ui.vertical(|ui| {
                            ui.set_width(label_width);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(message).size(font_size).color(foreground),
                                )
                                .wrap(),
                            );
                            if let Some(actions) = actions.take() {
                                ui.add_space(7.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(ui.available_width(), ui.spacing().interact_size.y),
                                    egui::Layout::right_to_left(egui::Align::Center)
                                        .with_main_wrap(true),
                                    actions,
                                );
                            }
                        });
                        if dismissible && small_icon_button(ui, Icon::X).clicked() {
                            dismissed = true;
                        }
                    });
                });
        });

    dismissed
}

/// A compact icon action painted as one borderless rounded layer.
///
/// Avoiding egui's native button frame prevents its global stroke from leaving
/// anti-aliased corner fragments around transparent and selected icon buttons.
pub(crate) const TOOLBAR_GAP: f32 = 2.0;
pub(crate) const TOOLBAR_STEP: f32 = ICON_BUTTON_SIZE + TOOLBAR_GAP;

/// Use translucent overlays so feedback is visible on canvas, sidebar and
/// selected rows without replacing the selection color.
pub(crate) fn action_fill(response: &Response, selected: bool) -> Color32 {
    let p = palette();
    let base = if selected { p.accent_soft } else { Color32::TRANSPARENT };
    let pressed = response.is_pointer_button_down_on();
    if !response.enabled() || !(pressed || response.hovered() || response.has_focus()) {
        return base;
    }
    let overlay = if p.dark {
        Color32::from_white_alpha(if pressed { 34 } else { 19 })
    } else {
        Color32::from_black_alpha(if pressed { 25 } else { 14 })
    };
    base.blend(overlay)
}

/// Selection and hover share a single neutral overlay, even when both apply.
pub(crate) fn navigation_fill(response: &Response, selected: bool) -> Color32 {
    let pressed = response.enabled() && response.is_pointer_button_down_on();
    let hovered = response.enabled() && (response.hovered() || response.has_focus());
    navigation_overlay(palette().dark, selected, hovered, pressed)
}

fn navigation_overlay(dark: bool, selected: bool, hovered: bool, pressed: bool) -> Color32 {
    if !(selected || hovered || pressed) {
        Color32::TRANSPARENT
    } else if dark {
        Color32::from_white_alpha(if pressed { 34 } else { 20 })
    } else {
        Color32::from_black_alpha(if pressed { 25 } else { 13 })
    }
}

pub(crate) fn singleline_field(ui: &mut Ui, width: f32, edit: egui::TextEdit<'_>) -> Response {
    ui.add_sized(
        [width, 36.0],
        edit.align(Align2::LEFT_CENTER)
            .margin(egui::Margin::symmetric(10, 0)),
    )
}

pub(crate) fn icon_button(ui: &mut Ui, glyph: Icon) -> Response {
    selectable_icon_button(ui, glyph, false)
}

/// A floating remove control that never reserves space in its parent.
pub(crate) fn corner_remove_button(
    ui: &mut Ui,
    owner: Rect,
    id: egui::Id,
    label: &str,
) -> Option<Response> {
    let center = owner.right_top() + Vec2::new(-1.0, 1.0);
    let rect = Rect::from_center_size(center, Vec2::splat(16.0));
    if !ui.rect_contains_pointer(owner) && !ui.rect_contains_pointer(rect) {
        return None;
    }
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    let response = response.action_tip(label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let colors = palette();
    ui.painter().circle(
        center,
        7.5,
        colors.surface.blend(action_fill(&response, false)),
        Stroke::new(1.0, colors.border),
    );
    paint_icon(
        ui,
        Rect::from_center_size(center, Vec2::splat(11.0)),
        Icon::X,
        if response.hovered() { colors.text } else { colors.muted },
    );
    Some(response)
}

pub(crate) fn danger_icon_button(ui: &mut Ui, glyph: Icon) -> Response {
    painted_icon_button(ui, glyph, IconState::Danger, ICON_BUTTON_SIZE, 16.0)
}

pub(crate) fn spinning_icon_button(ui: &mut Ui, glyph: Icon, spinning: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    crate::app::window_chrome::exclude(ui.ctx(), rect);
    let palette = palette();
    let fill = if spinning { Color32::TRANSPARENT } else { action_fill(&response, false) };
    let foreground = if spinning { palette.accent } else { palette.icon };
    let angle = if spinning {
        ui.ctx().request_repaint();
        ((ui.input(|i| i.time) / 0.9) * std::f64::consts::TAU) as f32
    } else {
        0.0
    };
    if ui.is_rect_visible(rect) {
        if fill != Color32::TRANSPARENT {
            paint_compact_rounded_background(ui, rect, rect.height() / 2.0, fill);
        }
        icons::paint_icon_rotated(
            ui,
            Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
            glyph,
            foreground,
            angle,
        );
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled() && !spinning, glyph.name()));
    if spinning {
        response
    } else {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// Side of the compact icon action, for callers that have to reserve room for
/// one before it is drawn.
pub(crate) const SMALL_ICON_BUTTON_SIZE: f32 = 28.0;

pub(crate) fn small_icon_button(ui: &mut Ui, glyph: Icon) -> Response {
    painted_icon_button(ui, glyph, IconState::Action(false), SMALL_ICON_BUTTON_SIZE, 15.0)
}

/// A help or status glyph uses the same hover surface as a small action,
/// while leaving clicks and keyboard focus to actual buttons.
pub(crate) fn hint_icon(ui: &mut Ui, glyph: Icon, color: Color32, label: &str) -> Response {
    hint_icon_internal(ui,glyph,color,label,false)
}
pub(crate) fn reading_help(ui:&mut Ui,label:&str)->Response{
    hint_icon_internal(ui,Icon::CircleHelp,palette().muted,label,true)
}
fn hint_icon_internal(ui:&mut Ui,glyph:Icon,color:Color32,label:&str,interactive:bool)->Response{
    let (rect,response)=ui.allocate_exact_size(Vec2::splat(SMALL_ICON_BUTTON_SIZE),if interactive{Sense::click()}else{Sense::hover()});
    if ui.is_rect_visible(rect) {
        let fill = action_fill(&response, false);
        if fill != Color32::TRANSPARENT {
            paint_compact_rounded_background(ui, rect, rect.height() / 2.0, fill);
        }
        paint_icon(ui, Rect::from_center_size(rect.center(), Vec2::splat(16.0)), glyph, color);
    }
    let response=response.on_hover_cursor(egui::CursorIcon::Help);
    if interactive {response.help_tip(label)}else{response.action_tip(label)}
}

pub(crate) const ICON_BUTTON_SIZE: f32 = 32.0;

enum IconState {
    Action(bool),
    Danger,
    Navigation(bool),
}

pub(crate) fn selectable_icon_button(ui: &mut Ui, glyph: Icon, selected: bool) -> Response {
    painted_icon_button(ui, glyph, IconState::Action(selected), ICON_BUTTON_SIZE, 16.0)
}

pub(crate) fn navigation_icon_button(ui: &mut Ui, glyph: Icon, selected: bool) -> Response {
    painted_icon_button(ui, glyph, IconState::Navigation(selected), ICON_BUTTON_SIZE, 16.0)
}

fn painted_icon_button(
    ui: &mut Ui,
    glyph: Icon,
    state: IconState,
    button_size: f32,
    icon_size: f32,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(button_size), Sense::click());
    crate::app::window_chrome::exclude(ui.ctx(), rect);
    let palette = palette();
    let fill = match state {
        IconState::Action(selected) => action_fill(&response, selected),
        IconState::Danger => action_fill(&response, false),
        IconState::Navigation(selected) => navigation_fill(&response, selected),
    };
    let foreground = match state {
        IconState::Danger => palette.error_text,
        IconState::Action(true) => palette.accent_text,
        IconState::Navigation(true) => palette.text,
        _ if response.hovered() || response.is_pointer_button_down_on() => palette.text,
        _ => palette.icon,
    };
    let label = glyph.name();

    if ui.is_rect_visible(rect) {
        if fill != Color32::TRANSPARENT {
            paint_compact_rounded_background(ui, rect, rect.height() / 2.0, fill);
        }
        let mut icon_center = rect.center();
        if glyph == Icon::Send {
            // The plane's ink is concentrated above the SVG's midpoint.
            icon_center.y += icon_size * (1.4 / 18.0);
        }
        paint_icon(
            ui,
            Rect::from_center_size(icon_center, Vec2::splat(icon_size)),
            glyph,
            foreground,
        );
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Keep the antialiasing fringe of a compact rounded control inside its
/// allocated rectangle. `epaint` feathers half of the configured width on
/// either side of the path, so the path is inset by that same half-width after
/// the outer bounds have been snapped to physical pixels.
fn paint_compact_rounded_background(ui: &Ui, rect: Rect, radius: f32, fill: Color32) {
    let pixels_per_point = ui.ctx().pixels_per_point();
    let feathering_in_pixels = ui.ctx().tessellation_options(|options| {
        if options.feathering {
            options.feathering_size_in_pixels
        } else {
            0.0
        }
    });
    let (paint_rect, paint_radius) =
        contained_feather_geometry(rect, radius, pixels_per_point, feathering_in_pixels);

    // The geometry is already aligned deliberately. Letting the tessellator
    // round it again would discard the half-pixel feather inset.
    ui.painter().add(
        egui::epaint::RectShape::filled(paint_rect, paint_radius, fill).with_round_to_pixels(false),
    );
}

fn contained_feather_geometry(
    rect: Rect,
    radius: f32,
    pixels_per_point: f32,
    feathering_in_pixels: f32,
) -> (Rect, f32) {
    let pixels_per_point = pixels_per_point.max(f32::EPSILON);
    let aligned_rect = rect.round_to_pixels(pixels_per_point);
    let inset = 0.5 * feathering_in_pixels.max(0.0) / pixels_per_point;
    (aligned_rect.shrink(inset), (radius - inset).max(0.0))
}

/// Align visible glyph bounds with the center of an adjacent icon.
pub(crate) fn visually_centered_text_y(center: f32, galley: &egui::Galley) -> f32 {
    center - galley.mesh_bounds.center().y
}

pub(crate) fn popup_frame(style: &egui::Style, progress: f32) -> egui::Frame {
    egui::Frame::popup(style)
        .fill(palette().surface.gamma_multiply(progress))
        .stroke(egui::Stroke::new(
            1.0,
            palette().border.gamma_multiply(progress),
        ))
        .shadow(egui::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: egui::Color32::from_black_alpha((32.0 * progress) as u8),
        })
        .corner_radius(9)
        .inner_margin(6)
}

/// Shared by settings, the reader and shelf menus.
pub(crate) fn navigation_button(ui: &mut Ui, glyph: Icon, label: &str, selected: bool) -> Response {
    navigation_row(ui, Some(glyph), label, selected, None, palette().text)
}

pub(crate) fn navigation_row(
    ui: &mut Ui,
    glyph: Option<Icon>,
    label: &str,
    selected: bool,
    trailing: Option<Icon>,
    foreground: Color32,
) -> Response {
    let desired_size = Vec2::new(ui.available_width(), 36.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click());
    let mut elided = false;
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 8.0, navigation_fill(&response, selected));
        let mut content = rect.shrink2(Vec2::new(10.0, 0.0));
        if let Some(glyph) = glyph {
            let icon = Rect::from_center_size(rect.left_center() + Vec2::new(18.5, 0.0), Vec2::splat(17.0));
            paint_icon(ui, icon, glyph, foreground);
            content.min.x = rect.left() + 38.0;
        }
        if let Some(glyph) = trailing {
            let icon = Rect::from_center_size(rect.right_center() - Vec2::new(16.0, 0.0), Vec2::splat(14.0));
            paint_icon(ui, icon, glyph, palette().muted);
            content.max.x = icon.left() - 6.0;
        }
        if content.is_positive() {
            let mut job = egui::text::LayoutJob::simple_singleline(
                label.to_owned(), TextStyle::Body.resolve(ui.style()), foreground,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(content.width());
            let painter = ui.painter_at(content);
            let galley = painter.layout_job(job);
            elided = galley.elided;
            let y = visually_centered_text_y(rect.center().y, &galley);
            painter.galley(egui::pos2(content.left(), y), galley, foreground);
        }
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if elided { response.action_tip(label) } else { response }
}

/// Full-width navigation/menu row with a left-aligned, single-line label.
pub(crate) fn navigation_text_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let desired_size = Vec2::new(ui.available_width(), 36.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, Sense::click());
    let fill = navigation_fill(&response, selected);
    let foreground = palette().text;

    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 8.0, fill);
        let content = rect.shrink2(Vec2::new(10.0, 0.0));
        if content.is_positive() && ui.is_rect_visible(content) {
            let mut job = egui::text::LayoutJob::simple(
                label.to_owned(),
                TextStyle::Body.resolve(ui.style()),
                foreground,
                content.width(),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(content.width());
            job.round_output_to_gui = false;
            let painter = ui.painter_at(content);
            let galley = painter.layout_job(job);
            let text_rect = Align2::LEFT_CENTER.align_size_within_rect(galley.size(), content);
            painter.galley(text_rect.min, galley, foreground);
        }
    }
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) const CHOICE_GAP: f32 = 4.0;

pub(crate) fn theme_option(language: AppLanguage, theme: AppTheme) -> (Icon, &'static str) {
    match theme {
        AppTheme::System => (Icon::Monitor, language.text("系统", "System")),
        AppTheme::Light => (Icon::Sun, language.text("浅色", "Light")),
        AppTheme::Dark => (Icon::Moon, language.text("深色", "Dark")),
    }
}

pub(crate) fn choice_button(ui: &mut Ui, label: &str, selected: bool) -> Response {
    sized_choice(ui, None, label, selected, None, false)
}

pub(crate) fn choice_icon_button(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> Response {
    sized_choice(ui, Some(icon), label, selected, None, false)
}

pub(crate) const THEME_ICON_SIZE: f32 = 18.0;
const CHOICE_ICON_GAP: f32 = 6.0;

// egui snaps the text origin and SVG edges independently. Center the SVG on
// the snapped glyphs, choosing the nearest square with matching pixel parity.
pub(crate) fn choice_icon_rect(ui: &Ui, slot: Rect, text: &egui::Galley) -> Rect {
    let scale = ui.pixels_per_point();
    let y = visually_centered_text_y(slot.center().y, text).round_to_pixels(scale);
    let center_y = y + text.mesh_bounds.center().y;
    let parity = (text.mesh_bounds.height() * scale).round().rem_euclid(2.0);
    let side_px = ((slot.height() * scale - parity) * 0.5).round() * 2.0 + parity;
    let center = egui::pos2(slot.center().x, center_y);
    Rect::from_center_size(center, Vec2::splat(side_px / scale)).round_to_pixels(scale)
}

pub(crate) fn sized_choice(ui: &mut Ui, icon: Option<Icon>, label: &str, selected: bool, cell:Option<f32>,align_left:bool) -> Response {
    const PADDING: f32 = 10.0;
    let icon_size = match icon {
        Some(Icon::StandardTheme | Icon::UserTheme) => THEME_ICON_SIZE,
        _ => 14.0,
    };
    let p = palette();
    let color = if selected { p.text } else { p.muted };
    let advance = if icon.is_some() { icon_size + CHOICE_ICON_GAP } else { 0.0 };
    let font = TextStyle::Button.resolve(ui.style());
    let text = if let Some(cell) = cell {
        let padding = if align_left { PADDING } else { 2.0 };
        let mut job = egui::text::LayoutJob::simple(
            label.to_owned(), font, color, (cell - advance - 2.0 * padding).max(1.0),
        );
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        ui.painter().layout_job(job)
    } else {
        ui.painter().layout_no_wrap(label.into(), font, color)
    };
    let width = advance + text.mesh_bounds.width();
    let size = Vec2::new(
        cell.unwrap_or(width + 2.0 * PADDING),
        32.0_f32.max(text.mesh_bounds.height() + 8.0),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response
        .widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), selected, label));
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, 8.0, navigation_fill(&response, selected));
        let left = if align_left || width>rect.width(){rect.left()+PADDING.min((rect.width()-width).max(0.)*0.5)}else{rect.center().x - width * 0.5};
        if let Some(icon) = icon {
            let center = egui::pos2(left + icon_size * 0.5, rect.center().y);
            let slot = Rect::from_center_size(center, Vec2::splat(icon_size));
            let bounds = if cell.is_some() {
                choice_icon_rect(ui, slot, &text)
            } else {
                slot
            };
            paint_icon(ui, bounds, icon, color);
        }
        let x = left + advance;
        let origin = egui::pos2(
            x - text.mesh_bounds.min.x,
            visually_centered_text_y(rect.center().y, &text),
        );
        // A focused, already-selected choice otherwise looks identical to its idle state.
        if response.has_focus() && !response.hovered() {
            ui.painter().hline(
                x..=x + text.mesh_bounds.width(),
                rect.bottom() - 3.0,
                Stroke::new(1.0, color),
            );
        }
        if align_left && text.elided {
            response.clone().action_tip(label);
        }
        ui.painter().with_clip_rect(rect).galley(origin, text, color);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn quiet_action_button(ui: &mut Ui, label: &str) -> Response {
    colored_quiet_action_button(ui, label, palette().text)
}

pub(crate) fn colored_quiet_action_button(ui: &mut Ui, label: &str, color: Color32) -> Response {
    let text =
        ui.painter()
            .layout_no_wrap(label.into(), TextStyle::Button.resolve(ui.style()), color);
    let size = (text.size() + egui::vec2(16.0, 8.0)).max(Vec2::new(56.0, 32.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    ui.painter()
        .rect_filled(rect, 8.0, action_fill(&response, false));
    let y = visually_centered_text_y(rect.center().y, &text);
    ui.painter().galley(
        egui::pos2(rect.center().x - text.size().x * 0.5, y),
        text,
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn decode_color_image(bytes: &[u8]) -> Result<ColorImage, image::ImageError> {
    let image = image::load_from_memory(bytes)?.into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn colored_quiet_action_has_hover_feedback_without_moving() {
        use super::*;
        let ctx = egui::Context::default();
        let draw = |events| {
            let mut bounds = Rect::NOTHING;
            let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                bounds = colored_quiet_action_button(ui, "Delete cache", palette().error_text).rect;
            });
            output.textures_delta.clear();
            let fill = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == bounds => Some(r.fill),
                _ => None,
            }).unwrap_or(Color32::TRANSPARENT);
            (bounds, fill)
        };
        let (bounds, idle) = draw(vec![]);
        let (hovered, hover) = draw(vec![egui::Event::PointerMoved(bounds.center())]);
        assert_eq!(idle, Color32::TRANSPARENT);
        assert_ne!(hover, idle);
        assert_eq!(hovered, bounds);
    }

    #[test]
    fn navigation_selection_and_hover_share_one_neutral_layer() {
        use super::*;
        for (dark, expected) in [
            (false, Color32::from_black_alpha(13)),
            (true, Color32::from_white_alpha(20)),
        ] {
            assert_eq!(navigation_overlay(dark, false, false, false), Color32::TRANSPARENT);
            assert_eq!(navigation_overlay(dark, true, false, false), expected);
            assert_eq!(navigation_overlay(dark, false, true, false), expected);
            assert_eq!(navigation_overlay(dark, true, true, false), expected);
            assert!(navigation_overlay(dark, true, true, true).a() > expected.a());
        }
    }


    #[cfg(not(target_os = "macos"))]
    #[test]
    fn modal_backdrop_is_not_clipped_below_the_caption() {
        use super::*;
        use crate::app::window_chrome;
        let ctx = egui::Context::default();
        for fullscreen in [false, true] {
            window_chrome::set_state(
                &ctx,
                window_chrome::WindowState {
                    fullscreen,
                    ..Default::default()
                },
            );
            for (size, progress) in [
                (Vec2::new(720.0, 520.0), 0.25),
                (Vec2::new(720.0, 520.0), 0.5),
                (Vec2::new(1200.0, 800.0), 1.0),
                (Vec2::new(1200.0, 800.0), 0.5),
                (Vec2::new(1200.0, 800.0), 0.25),
                (Vec2::new(1200.0, 800.0), 0.42 / 0.46),
            ] {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                let mut output = None;
                for _ in 0..2 {
                    let mut frame = ctx.run_ui(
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
                                    Vec2::new(screen.width(), window_chrome::HEIGHT),
                                ),
                            );
                            let response =
                                modal(&ctx, egui::Id::unique("caption-modal-test"), 0.46 * progress)
                                    .frame(egui::Frame::new().fill(Color32::WHITE))
                                    .show(&ctx, |ui| {
                                        ui.set_width(400.0);
                                        ui.set_height(300.0);
                                        ui.label("Settings");
                                    });
                            assert!(
                                response.response.rect.top() >= window_chrome::HEIGHT,
                                "modal content stays below the caption"
                            );
                            window_chrome::paint_controls(&ctx);
                            assert!(window_chrome::geometry(&ctx).buttons.iter().all(Option::is_none));
                        },
                    );
                    frame.textures_delta.clear();
                    output = Some(frame);
                }
                let output = output.unwrap();
                let tint = Color32::BLACK.gamma_multiply(0.46 * progress);
                let (backdrop_index, backdrop) = output
                    .shapes
                    .iter()
                    .enumerate()
                    .find(|(_, shape)| matches!(
                        &shape.shape,
                        egui::Shape::Rect(rect) if rect.rect == screen && rect.fill == tint
                    ))
                    .expect("actual modal backdrop paint");
                assert!(
                    backdrop.clip_rect.contains_rect(screen),
                    "modal backdrop clipping must include the header and all caption buttons: {:?}",
                    backdrop.clip_rect
                );
                let controls = Rect::from_min_size(
                    egui::pos2(screen.right() - window_chrome::CONTROLS_WIDTH, 0.0),
                    egui::vec2(window_chrome::CONTROLS_WIDTH, window_chrome::HEIGHT),
                );
                let mut captions = output.shapes.iter().enumerate().filter_map(|(index, shape)| {
                    match &shape.shape {
                        egui::Shape::Rect(rect) if rect.rect == controls => Some((index, rect.fill)),
                        _ => None,
                    }
                });
                if fullscreen {
                    assert!(captions.next().is_none(), "fullscreen hides the caption");
                    continue;
                }
                // Windows paints the already dimmed caption above the modal in one pass.
                let (index, fill) = captions.next().expect("visible caption background");
                assert!(index > backdrop_index);
                assert!(captions.next().is_none(), "caption must not be dimmed twice");
                assert_eq!(fill.a(), 255);
                let expected = palette().background.blend(tint);
                // The backdrop quantizes opacity to u8 before blending, the caption after.
                for (actual, expected) in fill.to_array().into_iter().zip(expected.to_array()) {
                    assert!(actual.abs_diff(expected) <= 1, "{fill:?} should match {expected:?}");
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn modal_backdrop_owns_clicks_over_caption_controls() {
        use crate::app::window_chrome;

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720.0, 520.0));
        let close = egui::pos2(screen.right() - 20.0, window_chrome::HEIGHT * 0.5);
        let mut backdrop_clicked = false;
        for step in 0..6 {
            let covered = (1..5).contains(&step);
            let mut events = vec![egui::Event::PointerMoved(close)];
            if step == 3 || step == 4 {
                events.push(egui::Event::PointerButton {
                    pos: close,
                    button: egui::PointerButton::Primary,
                    pressed: step == 3,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            window_chrome::set_state(
                &ctx,
                window_chrome::WindowState {
                    hovered_button: Some(2),
                    pressed_button: Some(2),
                    ..Default::default()
                },
            );
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |_| {
                    window_chrome::begin_frame(&ctx);
                    window_chrome::header(
                        &ctx,
                        Rect::from_min_size(
                            screen.min,
                            egui::vec2(screen.width(), window_chrome::HEIGHT),
                        ),
                    );
                    if covered {
                        let dialog = modal(&ctx, egui::Id::unique("caption-hit-test"), 0.46)
                            .show(&ctx, |ui| ui.label("Settings"));
                        backdrop_clicked |= dialog.backdrop_response.clicked();
                    }
                    window_chrome::paint_controls(&ctx);
                    assert_eq!(window_chrome::geometry(&ctx).buttons[2].is_none(), covered);
                    assert!(!window_chrome::take_close_request(&ctx));
                },
            );
            output.textures_delta.clear();
            assert_eq!(
                output.shapes.iter().any(|shape| matches!(
                    &shape.shape,
                    egui::Shape::Rect(rect) if rect.fill == Color32::from_rgb(196, 43, 28)
                )),
                !covered
            );
            if covered {
                assert_ne!(output.platform_output.cursor_icon, egui::CursorIcon::PointingHand);
            }
        }
        assert!(backdrop_clicked);
    }

    use super::*;

    #[test]
    fn navigation_text_is_visually_centered_with_its_icon() {
        let ctx = egui::Context::default();
        let mut expected = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                for (label, size) in [("System", 12.0), ("Typography", 14.0), ("PDF OCR", 20.0)] {
                    ui.style_mut()
                        .text_styles
                        .insert(TextStyle::Body, egui::FontId::proportional(size));
                    let response = navigation_button(ui, Icon::Settings, label, false);
                    expected.push((label, response.rect.center().y));
                }
            });
        });
        for (label, center) in expected {
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some(text),
                    _ => None,
                })
                .expect("navigation label is painted");
            assert!((text.pos.y + text.galley.mesh_bounds.center().y - center).abs() < 0.01);
        }
        output.textures_delta.clear();
    }

    #[test]
    fn app_themes_select_the_matching_egui_theme() {
        assert_eq!(
            egui_theme_preference(AppTheme::System),
            egui::ThemePreference::System
        );
        assert_eq!(
            egui_theme_preference(AppTheme::Light),
            egui::ThemePreference::Light
        );
        assert_eq!(
            egui_theme_preference(AppTheme::Dark),
            egui::ThemePreference::Dark
        );
    }

    #[test]
    fn egui_emits_a_native_theme_command_when_the_theme_changes() {
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.sync_window_theme = true);
        ctx.set_theme(egui::Theme::Dark);

        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        let commands = &output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .expect("root viewport output")
            .commands;
        assert!(commands.iter().any(|command| matches!(
            command,
            egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark)
        )));
        output.textures_delta.clear();
    }

    #[test]
    fn system_theme_preference_tracks_runtime_system_theme_changes() {
        let ctx = egui::Context::default();
        let mut dark_input = egui::RawInput::default();
        dark_input.system_theme = Some(egui::Theme::Dark);
        let mut output = ctx.run_ui(dark_input, |_| {});
        output.textures_delta.clear();

        set_theme(&ctx, AppTheme::System);
        assert_eq!(theme_preference(), AppTheme::System);
        assert_eq!(theme(), egui::Theme::Dark);

        let mut light_input = egui::RawInput::default();
        light_input.system_theme = Some(egui::Theme::Light);
        let mut output = ctx.run_ui(light_input, |_| {});
        output.textures_delta.clear();
        assert!(sync_system_theme(&ctx, AppTheme::System));
        assert_eq!(theme(), egui::Theme::Light);
    }

    #[test]
    fn interface_line_spacing_scales_with_the_configured_font() {
        assert!(
            (interface_extra_text_line_spacing(EGUI_BASE_FONT_SIZE)
                - EGUI_BASE_EXTRA_TEXT_LINE_SPACING)
                .abs()
                < f32::EPSILON
        );
        assert!(
            interface_extra_text_line_spacing(24.0)
                > interface_extra_text_line_spacing(EGUI_BASE_FONT_SIZE)
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn chinese_system_ui_keeps_latin_and_cjk_on_the_same_font_baseline() {
        for language in [AppLanguage::English, AppLanguage::SimplifiedChinese] {
            let ctx = egui::Context::default();
            apply_interface_typography(
                &ctx,
                &InterfaceTypography::default(),
                rebook_layout::default_monospace_font(),
                language,
            );
            interface_fonts::wait_for_monospace(&ctx);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                for size in [12.0, 14.0, 18.0] {
                    let galley = ui.painter().layout_no_wrap(
                        "AI排版".into(),
                        egui::FontId::proportional(size),
                        Color32::BLACK,
                    );
                    let glyphs = &galley.rows[0].glyphs;
                    println!(
                        "{language:?} {size}: Latin baseline={}, CJK baseline={}",
                        glyphs[0].pos.y, glyphs[2].pos.y
                    );
                    if language == AppLanguage::SimplifiedChinese {
                        for glyph in glyphs {
                            assert!((glyph.pos.y - glyphs[0].pos.y).abs() < 0.01);
                            assert!(
                                (glyph.font_face_height - glyphs[0].font_face_height).abs() < 0.01
                            );
                            assert!(
                                (glyph.font_face_ascent - glyphs[0].font_face_ascent).abs() < 0.01
                            );
                        }
                    }
                }
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn green_labels_remain_legible_on_each_theme_and_active_fill() {
        fn luminance(color: Color32) -> f32 {
            let [r, g, b, _] = egui::Rgba::from(color).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }

        for p in [Palette::light(), Palette::dark()] {
            for (ink, fill) in [
                (p.accent_text, p.surface),
                (p.accent_text, p.accent_soft),
                (p.on_accent, p.accent_solid),
            ] {
                let (a, b) = (luminance(ink), luminance(fill));
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(contrast >= 4.5, "{ink:?} on {fill:?} has contrast {contrast}");
            }
            assert_eq!(luminance(p.control_active) > luminance(p.accent_soft), p.dark);
        }
    }

    #[test]
    fn active_open_and_focus_outlines_are_crisp_theme_strokes() {
        for palette in [Palette::light(), Palette::dark()] {
            let ctx = egui::Context::default();
            apply_visuals(&ctx, &palette);
            let style = ctx.style_of(ctx.theme());
            let visuals = &style.visuals;

            for stroke in [
                visuals.widgets.active.bg_stroke,
                visuals.widgets.open.bg_stroke,
                visuals.selection.stroke,
            ] {
                assert!((stroke.width - 1.0).abs() < f32::EPSILON);
                assert_eq!(stroke.color, palette.accent);
            }
        }
    }

    #[test]
    fn rounded_controls_keep_pixel_snapping_and_antialiasing() {
        let ctx = egui::Context::default();
        configure_tessellation(&ctx);
        ctx.tessellation_options(|options| {
            assert!(options.feathering);
            assert!((options.feathering_size_in_pixels - 1.0).abs() < f32::EPSILON);
            assert!(options.round_rects_to_pixels);
        });
    }

    #[test]
    fn compact_rounding_contains_the_feathering_fringe() {
        let rect = Rect::from_min_max(egui::pos2(0.2, 0.4), egui::pos2(32.1, 32.2));
        let pixels_per_point = 1.25;
        let feathering_in_pixels = 1.0;
        let aligned_rect = rect.round_to_pixels(pixels_per_point);
        let inset = 0.5 * feathering_in_pixels / pixels_per_point;

        let (paint_rect, paint_radius) =
            contained_feather_geometry(rect, 6.0, pixels_per_point, feathering_in_pixels);

        let restored_outer_rect = paint_rect.expand(inset);
        for (actual, expected) in [
            (restored_outer_rect.min.x, aligned_rect.min.x),
            (restored_outer_rect.min.y, aligned_rect.min.y),
            (restored_outer_rect.max.x, aligned_rect.max.x),
            (restored_outer_rect.max.y, aligned_rect.max.y),
            (paint_radius + inset, 6.0),
        ] {
            assert!((actual - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn dialog_actions_share_the_same_minimum_geometry() {
        let ctx = egui::Context::default();
        let mut primary = Rect::NOTHING;
        let mut secondary = Rect::NOTHING;
        let mut danger = Rect::NOTHING;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            primary = dialog_action_button(ui, "Update", true).rect;
            secondary = dialog_action_button(ui, "Later", false).rect;
            danger = dialog_danger_button(ui, "Remove").rect;
        })
        .drop_without_applying_deltas();

        assert_eq!(primary.size(), Vec2::new(68.0, 32.0));
        assert_eq!(secondary.size(), Vec2::new(68.0, 32.0));
        assert_eq!(danger.size(), Vec2::new(68.0, 32.0));
    }
}
