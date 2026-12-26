//! Opt-in exercise for the normal native window and worker routes. Uses only
//! the isolated --smoke-test profile, never a user's running shelf.
use super::*;
use std::path::PathBuf;

pub(super) struct WindowCheck {
    pub(super) first: Option<PathBuf>,
    other: PathBuf,
    phase: Phase,
}

enum Phase {
    InShelf,
    Returning,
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
            first: None,
            other: std::env::var_os("TORTO_SMOKE_SECOND_BOOK")?.into(),
            phase: Phase::InShelf,
        })
    }

    pub(super) fn advance(
        &mut self,
        app: &mut Application,
        events: &ActiveEventLoop,
    ) -> Result<bool, String> {
        match self.phase {
            Phase::InShelf => {
                if !app.readers.is_empty() || app.shelf_reader.is_none() {
                    return Err("default open did not stay in the shelf window".into());
                }
                if !app.app.has_reader() {
                    return Ok(false);
                }
                let first = self.first.as_ref().ok_or("missing initial book path")?;
                app.app.open_book_in_new_window(first);
                app.handle_launches(events);
                if !app.readers.is_empty() || app.shelf_reader.is_none() {
                    return Err("a detached reader duplicated the shelf reader".into());
                }
                app.leave_shelf_reader(false);
                self.phase = Phase::Returning;
            }
            Phase::Returning => {
                if app.shelf_reader.is_some() {
                    return Ok(false);
                }
                if app.app.reader_expected() || app.shelf_hidden {
                    return Err("return to the original shelf failed".into());
                }
                crate::smoke::stage("shelf-reader-passed");
                app.app.open_book_in_new_window(self.first.as_ref().unwrap());
                app.handle_launches(events);
                self.phase = Phase::Start;
            }
            Phase::Start => {
                let Some(&first) = app.readers.keys().next() else {
                    return Ok(false);
                };
                app.app.open_book_in_new_window(&self.other);
                app.app.open_book_in_new_window(&self.other);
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
                // A normal click must restore the existing detached window.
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
                app.app.open_book_in_new_window(&self.other);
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
