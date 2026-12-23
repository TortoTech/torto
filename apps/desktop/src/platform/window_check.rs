//! Opt-in exercise for the normal native window and worker routes. Uses only
//! the isolated --smoke-test profile, never a user's running shelf.
use super::*;
use std::path::PathBuf;

pub(super) struct WindowCheck {
    other: PathBuf,
    phase: Phase,
}

enum Phase {
    Start,
    Both(WindowKey),
    Minimized(WindowKey, Instant),
    Activated(WindowKey, bool),
    Closed(WindowKey),
    Reopened(WindowKey),
}

impl WindowCheck {
    pub(super) fn from_env() -> Option<Self> {
        if !crate::smoke::expects_book() {
            return None;
        }
        Some(Self {
            other: std::env::var_os("TORTO_SMOKE_SECOND_BOOK")?.into(),
            phase: Phase::Start,
        })
    }

    pub(super) fn advance(
        &mut self,
        app: &mut Application,
        events: &ActiveEventLoop,
    ) -> Result<bool, String> {
        match self.phase {
            Phase::Start => {
                let Some(&first) = app.readers.keys().next() else {
                    return Ok(false);
                };
                app.app.open_book(&self.other);
                app.app.open_book(&self.other);
                app.handle_launches(events);
                if app.readers.len() != 2 || app.next_key != first + 1 {
                    return Err(
                        "duplicate opening was not coalesced, or books are identical".into(),
                    );
                }
                self.phase = Phase::Both(first);
            }
            Phase::Both(first) => {
                if !app.readers.values().all(|r| r.view.presented) {
                    return Ok(false);
                }
                let shelf = app.host.window.as_ref().unwrap().window.id();
                app.window_event(events, shelf, WindowEvent::CloseRequested);
                if !app.shelf_hidden || app.exit_requested {
                    return Err("closing shelf closed readers".into());
                }
                app.user_event(events, UserEvent::ActivateInstance);
                let restored = app.host.window.as_ref().ok_or("missing shelf window")?;
                if app.shelf_hidden || app.key_for(restored.window.id()) != Some(SHELF) {
                    return Err("shelf was not restored".into());
                }
                let second = &app.readers[&app.next_key]
                    .host
                    .window
                    .as_ref()
                    .unwrap()
                    .window;
                second.set_minimized(true);
                self.phase = Phase::Minimized(first, Instant::now());
            }
            Phase::Minimized(first, since) => {
                if since.elapsed() < Duration::from_secs(1) {
                    return Ok(false);
                }
                let key = app.next_key;
                let window = &app.readers[&key].host.window.as_ref().unwrap().window;
                if window.is_minimized() == Some(false) {
                    return Err("second reader did not minimize".into());
                }
                let second = window.id();
                // Some CI desktops do not grant focus to the test process.
                let had_focus = app.host.window.as_ref().unwrap().window.has_focus();
                app.app.open_book(&self.other);
                app.handle_launches(events);
                if app.key_for(second) != Some(key) || app.next_key != key {
                    return Err("duplicate reader".into());
                }
                self.phase = Phase::Activated(first, had_focus);
            }
            Phase::Activated(first, had_focus) => {
                let window = &app.readers[&app.next_key]
                    .host
                    .window
                    .as_ref()
                    .unwrap()
                    .window;
                if window.is_minimized() == Some(true) || (had_focus && !window.has_focus()) {
                    return Ok(false);
                }
                if window.has_focus() {
                    crate::smoke::stage("existing-reader-focused");
                }
                let second = window.id();
                app.window_event(events, second, WindowEvent::CloseRequested);
                self.phase = Phase::Closed(first);
            }
            Phase::Closed(first) => {
                if app.readers.len() != 1 {
                    return Ok(false);
                }
                let old = app.next_key;
                #[cfg(target_os = "linux")]
                {
                    let shelf = app.host.window.as_ref().unwrap().window.id();
                    app.window_event(events, shelf, WindowEvent::CloseRequested);
                    if !app.shelf_hidden || app.exit_requested {
                        return Err("cannot test opening a book with shelf closed".into());
                    }
                    if winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(events)
                        && app.host.window.is_some()
                    {
                        return Err("Wayland shelf was not detached".into());
                    }
                }
                app.app.open_book(&self.other);
                app.handle_launches(events);
                if app.next_key == old || !app.readers.contains_key(&first) {
                    return Err("reader was not reopened independently".into());
                }
                app.user_event(
                    events,
                    UserEvent::ForWindow(old, Box::new(UserEvent::RepaintAfter(Duration::ZERO))),
                );
                self.phase = Phase::Reopened(first);
            }
            Phase::Reopened(first) => {
                if app.readers.len() != 2 || !app.readers.contains_key(&first) {
                    return Err("sibling reader lost".into());
                }
                let ready = app.readers.values().all(|r| r.view.presented);
                #[cfg(target_os = "linux")]
                if ready {
                    app.user_event(events, UserEvent::ActivateInstance);
                    if app.shelf_hidden || app.host.window.is_none() {
                        return Err("shelf unavailable after hidden launch".into());
                    }
                }
                return Ok(ready);
            }
        }
        Ok(false)
    }
}
