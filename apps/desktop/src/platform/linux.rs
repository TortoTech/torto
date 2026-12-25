//! The desktop entry, Wayland app_id and X11 class share this identifier.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::app::window_chrome;
use egui::{CursorIcon, Pos2, Rect};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
use winit::platform::wayland::ActiveEventLoopExtWayland;
use winit::window::{ActivationToken, ResizeDirection, Window, WindowAttributes};

const APP_ID: &str = "org.tortotech.torto";
static TOKENS: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

static PROTOCOL: OnceLock<&'static str> = OnceLock::new();

pub(crate) fn display_protocol() -> Option<&'static str> {
    PROTOCOL.get().copied()
}

pub(crate) fn capture_activation_token() {
    // Before any workers or subprocesses start. Never pass the launcher's
    // one-shot token on to a browser, file picker or later reader window.
    *TOKENS.lock().unwrap() = (
        std::env::var("XDG_ACTIVATION_TOKEN").ok(),
        std::env::var("DESKTOP_STARTUP_ID").ok(),
    );
    winit::platform::startup_notify::reset_activation_token_env();
}

pub(super) fn attributes(events: &ActiveEventLoop, attrs: WindowAttributes) -> WindowAttributes {
    let attrs = attrs.with_decorations(false);
    let (wayland, x11) = std::mem::take(&mut *TOKENS.lock().unwrap());
    let is_wayland = events.is_wayland();
    let (attrs, token) = if is_wayland {
        use winit::platform::wayland::WindowAttributesExtWayland;
        (attrs.with_name(APP_ID, "torto"), wayland)
    } else {
        use winit::platform::x11::WindowAttributesExtX11;
        (attrs.with_name(APP_ID, "torto"), x11)
    };
    // Use the actual winit backend, including XWayland sessions.
    let _ = PROTOCOL.set(if is_wayland { "Wayland" } else { "X11" });
    let protocol = if is_wayland { "wayland" } else { "x11" };
    crate::diagnostics::log(
        "window.protocol",
        &[crate::diagnostics::Field::Text("protocol", protocol)],
    );
    if crate::smoke::enabled() {
        crate::smoke::stage(&format!("protocol={protocol}"));
    }
    match token {
        Some(token) => attrs.with_activation_token(ActivationToken::from_raw(token)),
        None => attrs,
    }
}

pub(super) fn begin_frame(ctx: &egui::Context, maximized: bool, fullscreen: bool) {
    let bottom = ctx.content_rect().top() + window_chrome::HEIGHT;
    let header_hovered = ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| p.y < bottom));
    window_chrome::set_state(
        ctx,
        window_chrome::WindowState {
            fullscreen,
            maximized,
            header_hovered,
            ..Default::default()
        },
    );
}

fn resize_edge(rect: Rect, pos: Pos2) -> Option<(ResizeDirection, CursorIcon)> {
    use ResizeDirection::*;
    const EDGE: f32 = 5.0;
    if !rect.contains(pos) {
        return None;
    }
    let left = pos.x - rect.left() < EDGE;
    let right = rect.right() - pos.x < EDGE;
    let top = pos.y - rect.top() < EDGE;
    let bottom = rect.bottom() - pos.y < EDGE;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => (NorthWest, CursorIcon::ResizeNwSe),
        (true, _, _, true) => (SouthWest, CursorIcon::ResizeNeSw),
        (_, true, true, _) => (NorthEast, CursorIcon::ResizeNeSw),
        (_, true, _, true) => (SouthEast, CursorIcon::ResizeNwSe),
        (true, ..) => (West, CursorIcon::ResizeHorizontal),
        (_, true, ..) => (East, CursorIcon::ResizeHorizontal),
        (_, _, true, _) => (North, CursorIcon::ResizeVertical),
        (_, _, _, true) => (South, CursorIcon::ResizeVertical),
        _ => return None,
    })
}

pub(super) fn resize_cursor(ctx: &egui::Context) {
    let state = window_chrome::state(ctx);
    if !state.fullscreen
        && !state.maximized
        && let Some(pos) = ctx.input(|i| i.pointer.hover_pos().filter(|_| !i.pointer.any_down()))
        && let Some((_, icon)) = resize_edge(ctx.content_rect(), pos)
    {
        ctx.set_cursor_icon(icon);
    }
}

#[derive(Default)]
pub(super) struct CaptionInput {
    pointer: Option<winit::dpi::PhysicalPosition<f64>>,
    previous: Option<(Instant, Pos2)>,
}

impl CaptionInput {
    // Start the compositor operation on the press itself. Wayland needs the
    // current input serial, and the compositor may consume the release.
    pub(super) fn handle(
        &mut self,
        window: &Window,
        ctx: &egui::Context,
        event: &WindowEvent,
    ) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => self.pointer = Some(*position),
            WindowEvent::CursorLeft { .. } => self.pointer = None,
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Pressed,
                ..
            } => {
                let previous = self.previous.take();
                let Some(point) = self.pointer else {
                    return false;
                };
                if !window.has_focus() || window.fullscreen().is_some() {
                    return false;
                }
                let pos = egui::pos2(point.x as f32, point.y as f32) / ctx.pixels_per_point();
                if !window.is_maximized()
                    && let Some((edge, _)) = resize_edge(ctx.content_rect(), pos)
                {
                    return window.drag_resize_window(edge).is_ok();
                }
                let geometry = window_chrome::geometry(ctx);
                if !geometry.drag_enabled
                    || !geometry.header.is_some_and(|r| r.contains(pos))
                    || geometry.excluded.iter().any(|r| r.contains(pos))
                {
                    return false;
                }
                let now = Instant::now();
                if previous.is_some_and(|(time, at)| {
                    now.duration_since(time) < Duration::from_millis(400) && at.distance(pos) <= 6.0
                }) {
                    window.set_maximized(!window.is_maximized());
                } else {
                    self.previous = Some((now, pos));
                    return window.drag_window().is_ok();
                }
                return true;
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_hit_test_keeps_caption_buttons_and_content_clear() {
        use ResizeDirection::*;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(720.0, 520.0));
        for (x, y, edge) in [
            (1., 1., NorthWest),
            (360., 1., North),
            (719., 1., NorthEast),
            (719., 260., East),
            (719., 519., SouthEast),
            (360., 519., South),
            (1., 519., SouthWest),
            (1., 260., West),
        ] {
            assert_eq!(
                resize_edge(rect, egui::pos2(x, y)).map(|hit| hit.0),
                Some(edge)
            );
        }
        for pos in [rect.center(), egui::pos2(692., 6.), egui::pos2(-1., 42.)] {
            assert!(resize_edge(rect, pos).is_none());
        }
    }
}
