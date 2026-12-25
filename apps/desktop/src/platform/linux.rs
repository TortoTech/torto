//! The desktop entry, Wayland app_id and X11 class share this identifier.
use std::sync::Mutex;

use winit::event_loop::ActiveEventLoop;
use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
use winit::platform::wayland::ActiveEventLoopExtWayland;
use winit::window::{ActivationToken, WindowAttributes};

const APP_ID: &str = "org.tortotech.torto";
static TOKENS: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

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
    let (wayland, x11) = std::mem::take(&mut *TOKENS.lock().unwrap());
    let (attrs, protocol, token) = if events.is_wayland() {
        use winit::platform::wayland::WindowAttributesExtWayland;
        (attrs.with_name(APP_ID, "torto"), "wayland", wayland)
    } else {
        use winit::platform::x11::WindowAttributesExtX11;
        (attrs.with_name(APP_ID, "torto"), "x11", x11)
    };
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
