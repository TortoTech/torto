//! Shared client title bar. Native hit testing uses the same rectangles as painting.
use egui::{Color32, Pos2, Rect};
#[cfg(not(target_os = "macos"))]
use egui::{Sense, Stroke, Vec2};

pub(crate) const HEIGHT: f32 = 44.0;
#[cfg(not(target_os = "macos"))]
const BUTTON_SIZE: f32 = 32.0;
#[cfg(not(target_os = "macos"))]
const BUTTON_SPACING: f32 = 4.0;
#[cfg(not(target_os = "macos"))]
const RIGHT_PADDING: f32 = 12.0;
#[cfg(not(target_os = "macos"))]
const CONTROLS_LEFT_GAP: f32 = 8.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const CONTROLS_WIDTH: f32 = BUTTON_SIZE * 3.0 + BUTTON_SPACING * 2.0 + RIGHT_PADDING;

#[derive(Clone, Copy, Default)]
pub(crate) struct WindowState {
    pub fullscreen: bool,
    pub maximized: bool,
    pub header_hovered: bool,
    pub hovered_button: Option<usize>,
    pub pressed_button: Option<usize>,
}

#[derive(Clone, Default)]
pub(crate) struct Geometry {
    pub header: Option<Rect>,
    pub excluded: Vec<Rect>,
    pub buttons: [Option<Rect>; 3],
    pub drag_enabled: bool,
    background: Option<(Color32, egui::Theme)>,
    pub controls_visibility: Option<f32>,
    pub overlay_dim: f32,
    pub header_masks: Vec<(Rect, f32)>,
}

impl Geometry {
    fn controls_covered(&self, rect: Rect) -> bool {
        self.overlay_dim > 0.0
            || self.header_masks.iter().any(|(mask, opacity)| *opacity > 0.0 && mask.intersects(rect))
    }
}

fn state_id() -> egui::Id {
    egui::Id::unique("native-window-state")
}
fn geometry_id() -> egui::Id {
    egui::Id::unique("native-window-geometry")
}

fn controls_layer() -> egui::LayerId {
    // Native caption controls must stay above app overlays, including Tooltip
    // image previews. Sharing their order lets a newly opened preview dim them twice.
    egui::LayerId::new(egui::Order::Debug, egui::Id::unique("window-caption-buttons"))
}

pub(crate) fn set_state(ctx: &egui::Context, state: WindowState) {
    ctx.data_mut(|data| data.insert_temp(state_id(), state));
}
pub(crate) fn state(ctx: &egui::Context) -> WindowState {
    ctx.data(|data| data.get_temp(state_id()))
        .unwrap_or_default()
}
#[cfg(target_os = "macos")]
fn native_id(ctx: &egui::Context) -> u64 {
    ctx.data(|d| d.get_temp(egui::Id::unique("native-window-id"))).unwrap_or_default()
}

pub(crate) fn begin_frame(ctx: &egui::Context) {
    #[cfg(target_os = "macos")]
    {
        if let Some(inset) = rebook_macos_open_file::layout_titlebar_buttons(native_id(ctx), HEIGHT) {
            ctx.data_mut(|data| data.insert_temp(egui::Id::unique("mac-titlebar-inset"), inset));
        }
        let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
        let header_bottom = ctx.content_rect().top() + HEIGHT;
        let header_hovered = ctx.input(|input| input.pointer.hover_pos().is_some_and(|pos| pos.y < header_bottom));
        set_state(ctx, WindowState { fullscreen, header_hovered, ..Default::default() });
    }
    ctx.data_mut(|data| data.insert_temp(geometry_id(), Geometry::default()));
}
pub(crate) fn geometry(ctx: &egui::Context) -> Geometry {
    ctx.data(|data| data.get_temp(geometry_id()))
        .unwrap_or_default()
}
pub(crate) fn body_rect(ctx: &egui::Context) -> Rect {
    let mut rect = ctx.content_rect();
    if let Some(header) = geometry(ctx).header {
        rect.min.y = rect.top().max(header.bottom());
    }
    rect
}

/// Create a child UI with a real layout boundary, independent of the parent's minimum size.
pub(crate) fn bounded_ui<R>(
    ui: &mut egui::Ui,
    rect: Rect,
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    #[cfg(target_os = "macos")]
    let rect = Rect::from_min_max(Pos2::new(rect.left().max(left_edge(ui.ctx())), rect.top()), rect.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.set_clip_rect(ui.clip_rect().intersect(rect));
        content(ui)
    })
    .inner
}

pub(crate) fn reserve_width(ctx: &egui::Context) -> f32 {
    #[cfg(target_os = "macos")]
    { let _ = ctx; 0.0 }
    #[cfg(not(target_os = "macos"))]
    { if state(ctx).fullscreen { 0.0 } else { CONTROLS_WIDTH + CONTROLS_LEFT_GAP } }
}
pub(crate) fn header(ctx: &egui::Context, rect: Rect) {
    let drag_enabled = !state(ctx).fullscreen;
    ctx.data_mut(|data| {
        let geometry = data.get_temp_mut_or_default::<Geometry>(geometry_id());
        geometry.header = Some(rect);
        geometry.drag_enabled = drag_enabled;
    });
}
pub(crate) fn exclude(ctx: &egui::Context, rect: Rect) {
    ctx.data_mut(|data| {
        let geometry = data.get_temp_mut_or_default::<Geometry>(geometry_id());
        if geometry
            .header
            .is_some_and(|header| header.intersects(rect))
        {
            geometry.excluded.push(rect);
        }
    });
}
pub(crate) fn set_background(ctx: &egui::Context, color: Color32) {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Geometry>(geometry_id())
            .background = Some((color, crate::ui::theme()))
    });
}

pub(crate) fn set_controls_visibility(ctx: &egui::Context, visibility: f32) {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Geometry>(geometry_id())
            .controls_visibility = Some(visibility.clamp(0.0, 1.0));
    });
}

/// Match the app backdrop over caption buttons, which must remain above modal layers.
pub(crate) fn dim_controls(ctx: &egui::Context, opacity: f32) {
    ctx.data_mut(|data| {
        let geometry = data.get_temp_mut_or_default::<Geometry>(geometry_id());
        geometry.overlay_dim = 1.0 - (1.0 - geometry.overlay_dim) * (1.0 - opacity.clamp(0.0, 1.0));
        geometry.drag_enabled = false;
    });
}

pub(crate) fn dim_header(ctx: &egui::Context, opacity: f32, left: f32) {
    ctx.data_mut(|data| {
        let geometry = data.get_temp_mut_or_default::<Geometry>(geometry_id());
        if let Some(mut rect) = geometry.header {
            rect.min.x = left.clamp(rect.left(), rect.right());
            geometry.header_masks.push((rect, opacity.clamp(0.0, 1.0)));
        }
        geometry.drag_enabled = false;
    });
}

fn paint_header_masks(ctx: &egui::Context) {
    let geometry = geometry(ctx);
    if geometry.header_masks.is_empty() {
        return;
    }
    let Some(header) = geometry.header else {
        return;
    };
    // Append header scrims to the controls' paint layer so they cannot reorder
    // independently when a caption button is hovered or pressed.
    let painter = ctx.layer_painter(controls_layer()).with_clip_rect(header);
    for (rect, opacity) in geometry.header_masks {
        painter.rect_filled(rect, 0.0, Color32::BLACK.gamma_multiply(opacity));
    }
}

pub(crate) fn block_drag(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Geometry>(geometry_id())
            .drag_enabled = false
    });
}

pub(crate) fn fallback_header(ui: &mut egui::Ui) {
    egui::Panel::top("window-titlebar")
        .exact_size(HEIGHT)
        .frame(egui::Frame::new().fill(crate::ui::palette().background))
        .show(ui, |ui| {
            header(ui.ctx(), ui.max_rect());
            #[cfg(not(target_os = "macos"))]
            ui.painter().text(
                ui.max_rect().left_center() + Vec2::new(16.0, 0.0),
                egui::Align2::LEFT_CENTER,
                "Torto",
                egui::FontId::proportional(14.0),
                crate::ui::palette().text,
            );
        });
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn paint_controls(ctx: &egui::Context) {
    let state = state(ctx);
    let geometry = geometry(ctx);
    let visibility = geometry.controls_visibility.unwrap_or(1.0);
    if state.fullscreen || visibility <= 0.02 {
        paint_header_masks(ctx);
        return;
    }
    let rect = geometry.header.unwrap_or_else(|| {
        Rect::from_min_size(
            ctx.content_rect().min,
            Vec2::new(ctx.content_rect().width(), HEIGHT),
        )
    });
    let origin = Pos2::new(rect.right() - CONTROLS_WIDTH, rect.top());
    let controls = Rect::from_min_size(origin, Vec2::new(CONTROLS_WIDTH, rect.height()));
    let buttons: [Rect; 3] = std::array::from_fn(|index| {
        let x = origin.x + (BUTTON_SIZE + BUTTON_SPACING) * index as f32;
        let y = origin.y + ((rect.height() - BUTTON_SIZE) * 0.5).max(0.0);
        Rect::from_min_size(Pos2::new(x, y), Vec2::splat(BUTTON_SIZE))
    });

    let mut hovered = [false; 3];
    let mut pressed = [false; 3];
    // Keep the top paint layer free of widgets so a backdrop can receive
    // pointer input anywhere it covers, including the caption.
    if !geometry.controls_covered(controls) {
        egui::Area::new(egui::Id::unique("window-caption-button-input"))
            .fade_in(false)
            .order(egui::Order::Middle)
            .fixed_pos(origin)
            .constrain(false)
            .default_size(controls.size())
            .show(ctx, |ui| {
                ui.allocate_space(controls.size());
                for (index, btn_rect) in buttons.into_iter().enumerate() {
                    let response = ui
                        .interact(btn_rect, ui.scope_id().with(index), Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    hovered[index] = response.hovered() || state.hovered_button == Some(index);
                    pressed[index] =
                        response.is_pointer_button_down_on() || state.pressed_button == Some(index);
                    if response.clicked() {
                        match index {
                            0 => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                            1 => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(
                                !state.maximized,
                            )),
                            _ => ctx.data_mut(|data| {
                                data.insert_temp(egui::Id::unique("window-close-requested"), true);
                            }),
                        }
                    }
                }
            });
        ctx.data_mut(|data| {
            let geometry = data.get_temp_mut_or_default::<Geometry>(geometry_id());
            geometry.buttons = buttons.map(Some);
            geometry.excluded.extend(buttons);
        });
        if state.hovered_button.is_some() {
            // Non-client moves do not update egui's pointer response.
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    let mut painter = ctx.layer_painter(controls_layer());
    painter.set_opacity(visibility);
    // The reader restores the interface theme before the final caption pass.
    // Keep controls and hover fills on the same theme as their header.
    let palette = geometry.background.map_or_else(crate::ui::palette, |(_, theme)| {
        crate::ui::theme_palette(theme)
    });
    let dim = geometry.overlay_dim.clamp(0.0, 1.0);
    let apply_dim = |color: Color32| -> Color32 {
        if dim <= 0.0 {
            return color;
        }
        let factor = 1.0 - dim;
        Color32::from_rgba_unmultiplied(
            (color.r() as f32 * factor).round() as u8,
            (color.g() as f32 * factor).round() as u8,
            (color.b() as f32 * factor).round() as u8,
            color.a(),
        )
    };
    painter.rect_filled(
        controls,
        0.0,
        apply_dim(geometry.background.map_or(palette.background, |(color, _)| color)),
    );
    for (index, btn_rect) in buttons.into_iter().enumerate() {
        if hovered[index] || pressed[index] {
            painter.rect_filled(
                btn_rect,
                6.0,
                apply_dim(if index == 2 {
                    Color32::from_rgb(196, 43, 28)
                } else if pressed[index] {
                    palette.active_weak_fill
                } else {
                    palette.hovered_weak_fill
                }),
            );
        }
        let color = apply_dim(if index == 2 && hovered[index] {
            Color32::WHITE
        } else {
            palette.text
        });
        let stroke = Stroke::new(1.5, color);
        let center = btn_rect.center();
        match index {
            0 => {
                let end = Vec2::new(5.25, 0.0);
                painter.line_segment([center - end, center + end], stroke);
            }
            1 if state.maximized => {
                let back = Rect::from_center_size(
                    center + Vec2::new(1.5, -1.5),
                    Vec2::splat(8.5),
                );
                painter.line_segment([back.left_top(), back.right_top()], stroke);
                painter.line_segment([back.right_top(), back.right_bottom()], stroke);
                painter.rect_stroke(
                    Rect::from_center_size(center + Vec2::new(-1.0, 1.0), Vec2::splat(8.5)),
                    1.5,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
            1 => {
                painter.rect_stroke(
                    Rect::from_center_size(center, Vec2::splat(10.5)),
                    1.5,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
            _ => {
                let diagonal = Vec2::splat(4.5);
                let other = Vec2::new(4.5, -4.5);
                painter.line_segment([center - diagonal, center + diagonal], stroke);
                painter.line_segment([center - other, center + other], stroke);
            }
        }
    }
    paint_header_masks(ctx);
}

pub(crate) fn take_close_request(ctx: &egui::Context) -> bool {
    ctx.data_mut(|data| data.remove_temp::<bool>(egui::Id::unique("window-close-requested")))
        .unwrap_or(false)
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;
    #[test]
    fn caption_uses_reader_theme_even_after_the_interface_theme_is_restored() {
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let palette = crate::ui::theme_palette(theme);
            let mut output = ctx.run_ui(Default::default(), |_| {
                begin_frame(&ctx);
                ctx.data_mut(|data| {
                    data.get_temp_mut_or_default::<Geometry>(geometry_id()).background =
                        Some((palette.background, theme));
                });
                paint_controls(&ctx);
            });
            output.textures_delta.clear();
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::LineSegment { stroke, .. } if stroke.color == palette.text
            )));
        }
    }

    #[test]
    fn caption_rectangles_stay_inside_header_across_widths_and_fullscreen() {
        let ctx = egui::Context::default();
        for width in [720.0, 1200.0, 1920.0] {
            let band = Rect::from_min_size(Pos2::ZERO, Vec2::new(width, HEIGHT));
            for _ in 0..2 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 800.0))),
                        ..Default::default()
                    },
                    |_| {
                        begin_frame(&ctx);
                        header(&ctx, band);
                        paint_controls(&ctx);
                    },
                );
                output.textures_delta.clear();
            }
            let geometry = geometry(&ctx);
            let y = (HEIGHT - BUTTON_SIZE) * 0.5;
            let x0 = width - CONTROLS_WIDTH;
            let step = BUTTON_SIZE + BUTTON_SPACING;
            assert_eq!(
                geometry.buttons[0],
                Some(Rect::from_min_size(
                    Pos2::new(x0, y),
                    Vec2::splat(BUTTON_SIZE)
                ))
            );
            assert_eq!(
                geometry.buttons[1],
                Some(Rect::from_min_size(
                    Pos2::new(x0 + step, y),
                    Vec2::splat(BUTTON_SIZE)
                ))
            );
            assert_eq!(
                geometry.buttons[2],
                Some(Rect::from_min_size(
                    Pos2::new(x0 + step * 2.0, y),
                    Vec2::splat(BUTTON_SIZE)
                ))
            );
            assert!(
                geometry
                    .buttons
                    .into_iter()
                    .all(|rect| band.contains_rect(rect.unwrap()))
            );
        }
        set_state(
            &ctx,
            WindowState {
                fullscreen: true,
                ..Default::default()
            },
        );
        let mut output = ctx.run_ui(Default::default(), |_| {
            begin_frame(&ctx);
            header(
                &ctx,
                Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, HEIGHT)),
            );
            paint_controls(&ctx);
        });
        output.textures_delta.clear();
        assert!(geometry(&ctx).buttons.iter().all(Option::is_none));
    }
    #[test]
    fn bounded_header_ui_releases_parent_minimum_width() {
        for width in [720.0, 1200.0] {
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 520.0))),
                    ..Default::default()
                },
                |root| {
                    begin_frame(&ctx);
                    egui::Panel::top("test-caption")
                        .show_separator_line(false)
                        .frame(egui::Frame::new())
                        .exact_size(HEIGHT)
                        .show(root, |ui| {
                            let full = ui.max_rect();
                            header(ui.ctx(), full);
                            let bounds = Rect::from_min_max(
                                full.min + Vec2::new(16.0, 0.0),
                                Pos2::new(
                                    full.right() - reserve_width(ui.ctx()) - 12.0,
                                    full.bottom(),
                                ),
                            );
                            bounded_ui(ui, bounds, |ui| {
                                assert!((ui.available_width() - bounds.width()).abs() < 0.01);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let button =
                                            crate::ui::icon_button(ui, crate::ui::Icon::Settings);
                                        assert!(bounds.contains_rect(button.rect));
                                        assert!(ui.clip_rect().right() <= bounds.right());
                                    },
                                );
                            });
                        });
                    paint_controls(&ctx);
                    let geometry = geometry(&ctx);
                    let first = geometry.buttons[0].unwrap();
                    assert!(
                        geometry
                            .excluded
                            .iter()
                            .filter(|rect| rect.left() < first.left())
                            .all(|rect| rect.right() <= first.left())
                    );
                    assert_eq!(body_rect(&ctx).top(), HEIGHT);
                },
            );
            output.textures_delta.clear();
        }
    }

    #[test]
    fn backdrops_cover_caption_controls_and_follow_fullscreen() {
        let ctx = egui::Context::default();
        for fullscreen in [false, true] {
            set_state(
                &ctx,
                WindowState {
                    fullscreen,
                    ..Default::default()
                },
            );
            let mut output = None;
            for _ in 0..2 {
                let mut frame = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 520.0))),
                        ..Default::default()
                    },
                    |_| {
                        begin_frame(&ctx);
                        header(
                            &ctx,
                            Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, HEIGHT)),
                        );
                        dim_header(&ctx, 0.31, 256.0);
                        dim_controls(&ctx, 0.46);
                        paint_controls(&ctx);
                        assert!(!geometry(&ctx).drag_enabled);
                    },
                );
                frame.textures_delta.clear();
                output = Some(frame);
            }
            let output = output.unwrap();
            let header_mask = Rect::from_min_max(Pos2::new(256.0, 0.0), Pos2::new(720.0, HEIGHT));
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == header_mask && rect.fill == Color32::BLACK.gamma_multiply(0.31))), "drawer backdrop covers the header and native controls: {:?}", output.shapes);
            if !fullscreen {
                let controls = Rect::from_min_size(
                    Pos2::new(720.0 - CONTROLS_WIDTH, 0.0),
                    Vec2::new(CONTROLS_WIDTH, HEIGHT),
                );
                let bg = crate::ui::palette().background;
                let dimmed_bg = Color32::from_rgba_unmultiplied(
                    ((bg.r() as f32) * (1.0 - 0.46)).round() as u8,
                    ((bg.g() as f32) * (1.0 - 0.46)).round() as u8,
                    ((bg.b() as f32) * (1.0 - 0.46)).round() as u8,
                    bg.a(),
                );
                let caption_index = output.shapes.iter().position(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == controls && rect.fill == dimmed_bg)).expect("pre-dimmed caption background");
                let mask_index = output.shapes.iter().position(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == header_mask && rect.fill == Color32::BLACK.gamma_multiply(0.31))).unwrap();
                assert!(
                    caption_index < mask_index,
                    "drawer header tint must stay above the caption background"
                );
            }
        }
    }

    #[test]
    fn fullscreen_releases_buttons_and_disables_caption_dragging() {
        let ctx = egui::Context::default();
        assert_eq!(reserve_width(&ctx), CONTROLS_WIDTH + CONTROLS_LEFT_GAP);
        set_state(
            &ctx,
            WindowState {
                fullscreen: true,
                ..Default::default()
            },
        );
        begin_frame(&ctx);
        header(
            &ctx,
            Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, HEIGHT)),
        );
        assert_eq!(reserve_width(&ctx), 0.0);
        assert!(!geometry(&ctx).drag_enabled);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn left_edge(ctx: &egui::Context) -> f32 {
    ctx.content_rect().left() + if state(ctx).fullscreen { 0.0 } else {
        ctx.data(|data| data.get_temp::<f32>(egui::Id::unique("mac-titlebar-inset"))).unwrap_or(90.0)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn paint_controls(ctx: &egui::Context) {
    paint_header_masks(ctx);
    let geometry = geometry(ctx);
    let screen = ctx.content_rect();
    let controls = Rect::from_min_max(screen.min, Pos2::new(left_edge(ctx), screen.top() + HEIGHT));
    rebook_macos_open_file::set_titlebar_buttons_visibility(
        native_id(ctx),
        geometry.controls_visibility.unwrap_or(1.0) * (1.0 - geometry.overlay_dim),
        !geometry.controls_covered(controls),
    );
    let Some(header) = geometry.header.filter(|_| geometry.drag_enabled) else { return };
    let pointer = ctx.input(|input| input.pointer.clone());
    let Some(pos) = pointer.interact_pos() else { return };
    if pos.x < left_edge(ctx) || !header.contains(pos) || geometry.excluded.iter().any(|rect| rect.contains(pos)) { return; }
    if pointer.button_double_clicked(egui::PointerButton::Primary) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!ctx.input(|input| input.viewport().maximized.unwrap_or(false))));
    } else if pointer.primary_pressed() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    #[test]
    fn pointer_hover_does_not_reenter_the_egui_context_lock() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))),
            events: vec![egui::Event::PointerMoved(Pos2::new(300.0, 20.0))],
            ..Default::default()
        }, |ui| {
            begin_frame(ui.ctx());
            assert!(state(ui.ctx()).header_hovered);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn native_buttons_reserve_left_space_and_fullscreen_releases_it() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))), ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            ctx.data_mut(|data| data.insert_temp(egui::Id::unique("mac-titlebar-inset"), 88.0_f32));
            header(ctx, Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, HEIGHT)));
            assert_eq!(left_edge(ctx), 88.0);
            assert_eq!(reserve_width(ctx), 0.0);
            assert!(geometry(ctx).buttons.iter().all(Option::is_none));
            set_state(ctx, WindowState { fullscreen: true, ..Default::default() });
            header(ctx, Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, HEIGHT)));
            assert_eq!(left_edge(ctx), 0.0);
            assert!(!geometry(ctx).drag_enabled);
            assert_eq!(body_rect(ctx).top(), HEIGHT);
        });
        output.textures_delta.clear();
    }
}
