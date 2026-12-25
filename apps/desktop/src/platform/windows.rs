//! One event loop and one library per process. A reader keeps its own native
//! surface, egui context, opening task, renderer and reading session.
use super::*;

type SaveJob = Box<dyn FnOnce() -> Result<(), String> + Send>;

impl ReaderWindow {
    fn mount(&mut self, host: &mut WindowHost, app: &mut DesktopApp) {
        std::mem::swap(host, &mut self.host);
        app.swap_view(&mut self.view, &mut self.pane);
    }
}

impl Application {
    // winit serializes callbacks. Mount exactly one view for the duration of
    // each callback, including synchronous resize renders. The shelf is always
    // mounted between callbacks; worker results carry their original key.
    fn with_reader<R>(&mut self, key: WindowKey, f: impl FnOnce(&mut Self) -> R) -> R {
        debug_assert_eq!(self.host.proxy.key, SHELF);
        self.readers
            .get_mut(&key)
            .unwrap()
            .mount(&mut self.host, &mut self.app);
        let result = f(self);
        self.readers
            .get_mut(&key)
            .unwrap()
            .mount(&mut self.host, &mut self.app);
        result
    }

    pub(super) fn key_for(&self, id: WindowId) -> Option<WindowKey> {
        let matches = |host: &WindowHost| host.window.as_ref().is_some_and(|w| w.window.id() == id);
        if matches(&self.host) {
            return Some(SHELF);
        }
        self.readers
            .iter()
            .find_map(|(&key, reader)| matches(&reader.host).then_some(key))
    }

    fn redraw_all(&self) {
        for host in std::iter::once(&self.host).chain(self.readers.values().map(|r| &r.host)) {
            if let Some(state) = &host.window {
                state.window.request_redraw();
            }
        }
    }

    pub(super) fn show_shelf(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        if self.detached_shelf.is_some() {
            if let Err(error) = self.create_window(event_loop, "Torto", None) {
                self.app.report_open_error(error);
                return;
            }
            self.shelf_hidden = false;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = event_loop;
        if let Some(state) = &mut self.host.window {
            if self.shelf_hidden {
                self.shelf_hidden = false;
                state.window.set_visible(true);
                state.occluded = false;
                state.gpu.reader_visibility(false);
            }
            state.window.request_redraw();
        }
        self.restore_and_focus();
    }

    fn shelf_gpu(&self) -> Option<&GpuState> {
        #[cfg(target_os = "linux")]
        if let Some(gpu) = &self.detached_shelf {
            return Some(gpu);
        }
        self.host.window.as_ref().map(|state| &state.gpu)
    }

    pub(super) fn handle_launches(&mut self, event_loop: &ActiveEventLoop) {
        while self.shelf_gpu().is_some()
            && let Some(book) = self.app.take_launch()
        {
            if let Some((&key, reader)) =
                self.readers.iter_mut().find(|(_, r)| r.book_id == book.id)
            {
                if reader.saving {
                    reader.reactivate = true;
                } else {
                    self.with_reader(key, |this| this.restore_and_focus());
                }
                continue;
            }
            let gpu = self.shelf_gpu().unwrap().shared();
            self.next_key += 1;
            let key = self.next_key;
            let proxy = WindowProxy {
                key,
                global: self.host.proxy.global.clone(),
            };
            let title = format!("{} — Torto", book.title);
            self.readers.insert(
                key,
                ReaderWindow {
                    book_id: book.id.clone(),
                    host: WindowHost::new(&self.app, proxy, &self.runtime),
                    view: crate::app::WindowView::new(key),
                    pane: Box::default(),
                    saving: false,
                    reactivate: false,
                },
            );
            let result = self.with_reader(key, |this| {
                this.app.start_reader(book);
                this.create_window(event_loop, &title, Some(gpu))?;
                this.restore_and_focus();
                Ok::<_, String>(())
            });
            if let Err(error) = result {
                self.remove_reader(key);
                self.app.report_open_error(error);
                self.show_shelf(event_loop);
            }
        }
    }

    fn remove_reader(&mut self, key: WindowKey) {
        let Some(reader) = self.readers.remove(&key) else {
            return;
        };
        self.app.reader_closed(&reader.book_id, key);
        // Native resources must die on the event-loop thread. Book sources
        // and pending parser results may take much longer to drop.
        drop(reader.host);
        self.runtime
            .spawn_blocking(move || drop((reader.view, reader.pane)));
        if self.readers.is_empty() {
            rebook_layout::clear_raster_cache();
            if self.shelf_hidden {
                self.exit_requested = true;
            }
        }
        if let Some(state) = &self.host.window {
            state.window.request_redraw();
        }
    }

    fn close_reader(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        let back = self.readers[&key].view.back_to_shelf;
        if back {
            self.show_shelf(event_loop);
        }
        let job = self.with_reader(key, |this| this.app.update_save_job());
        self.readers.get_mut(&key).unwrap().saving = true;
        let proxy = self.host.proxy.global.clone();
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(job)
                .await
                .map_err(|e| e.to_string())
                .and_then(|result| result);
            let _ = proxy.send_event(UserEvent::ReaderSaved(key, result));
        });
    }

    fn reader_saved(&mut self, key: WindowKey, result: Result<(), String>) {
        let Some(reader) = self.readers.get_mut(&key) else {
            return;
        };
        if result.is_ok() && !reader.reactivate {
            self.remove_reader(key);
            return;
        }
        reader.saving = false;
        reader.reactivate = false;
        reader.host.close_requested = false;
        self.with_reader(key, |this| {
            this.app.close_failed(result.err());
            this.restore_and_focus();
            this.host.egui_ctx.request_repaint();
        });
    }

    pub(super) fn all_save_job(&mut self) -> SaveJob {
        let mut jobs = Vec::new();
        for key in self.readers.keys().copied().collect::<Vec<_>>() {
            jobs.push(self.with_reader(key, |this| this.app.update_save_job()));
        }
        jobs.push(self.app.update_save_job());
        Box::new(move || {
            let mut errors = vec![];
            for job in jobs {
                if let Err(error) = job() {
                    errors.push(error);
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("\n"))
            }
        })
    }

    fn handle_shelf_close(&mut self, _event_loop: &ActiveEventLoop) {
        self.host.close_requested = false;
        if self.readers.is_empty() {
            self.exit_requested = true;
        } else if let Some(state) = &mut self.host.window {
            self.shelf_hidden = true;

            state.occluded = true;
            state
                .gpu
                .release_offscreen_covers(&mut self.app, &self.host.egui_ctx);
            #[cfg(target_os = "linux")]
            if winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(_event_loop) {
                // Wayland cannot hide a toplevel. Drop both references to it,
                // retaining the renderer and egui textures for the next surface.
                let mut gpu = self.host.window.take().unwrap().gpu;
                gpu.detach_surface();
                self.detached_shelf = Some(gpu);
                self.host.modifiers = ModifiersState::default();
                return;
            }
            state.window.set_visible(false);
        }
    }
}

impl ApplicationHandler<UserEvent> for Application {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::ActiveEventLoopExtMacOS;
            event_loop.set_allows_automatic_window_tabbing(false);
        }
        if self.host.window.is_none() && !self.shelf_hidden {
            if let Err(error) = self.create_window(event_loop, "Torto", None) {
                self.fatal_error = Some(error);
                event_loop.exit();
                return;
            }
            self.handle_launches(event_loop);
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            self.update_repaint_schedule(event_loop);
        }
    }

    fn memory_warning(&mut self, _event_loop: &ActiveEventLoop) {
        self.handle_pressure();
        for key in self.readers.keys().copied().collect::<Vec<_>>() {
            self.with_reader(key, Self::handle_pressure);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::ForWindow(key, event) => {
                if self.readers.contains_key(&key) {
                    self.with_reader(key, |this| this.handle_user_event(event_loop, *event));
                } else if matches!(
                    *event,
                    UserEvent::ShelfOpen(_) | UserEvent::ReaderRendererReady(_)
                ) {
                    self.runtime.spawn_blocking(move || drop(event));
                }
            }
            UserEvent::ReaderSaved(key, result) => self.reader_saved(key, result),
            event => {
                let refresh = match &event {
                    UserEvent::ShelfSync(m) => Some(m.result.is_ok()),
                    UserEvent::ShelfSyncProgress(m)
                        if matches!(
                            m.progress,
                            crate::sync::SyncProgress::Stage {
                                stage: crate::sync::SyncStage::ReadingApplied,
                                ..
                            }
                        ) =>
                    {
                        Some(false)
                    }
                    _ => None,
                };
                let broadcast = matches!(
                    event,
                    UserEvent::Fonts(_)
                        | UserEvent::CustomFontsImported(_)
                        | UserEvent::SettingsCredentials(_)
                        | UserEvent::SettingsProviderModels(_)
                        | UserEvent::ShelfSync(_)
                        | UserEvent::ShelfSyncProgress(_)
                );
                self.handle_user_event(event_loop, event);
                if let Some(completed) = refresh {
                    for key in self.readers.keys().copied().collect::<Vec<_>>() {
                        self.with_reader(key, |this| this.app.refresh_synced_reader(completed));
                    }
                }
                if broadcast {
                    self.redraw_all();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.closing {
            return;
        }
        let revision = self.app.revision();
        match self.key_for(id) {
            None => return,
            Some(SHELF) => {
                self.handle_window_event(event_loop, id, event);
                if self.host.close_requested {
                    self.handle_shelf_close(event_loop);
                }
            }
            Some(key) => {
                if self.readers[&key].saving {
                    return;
                }
                let editing = self.readers[&key].view.editing_reading_theme();
                self.with_reader(key, |this| this.handle_window_event(event_loop, id, event));
                // One global draft, one editor. Never lose an open rename or save
                // dialog when the toolbar is clicked in a second book window.
                if !editing && self.readers[&key].view.editing_reading_theme()
                    && let Some(owner) = self.readers.iter().find_map(|(&other, window)| {
                        (other != key && !window.saving && window.view.editing_reading_theme()).then_some(other)
                    })
                {
                    self.readers.get_mut(&key).unwrap().view.dismiss_reading_panel();
                    self.with_reader(owner, |this| this.restore_and_focus());
                }
                let reader = &self.readers[&key];
                if reader.host.close_requested {
                    self.close_reader(event_loop, key);
                } else if reader.view.back_to_shelf {
                    if self.with_reader(key, |this| this.app.has_reader()) {
                        self.readers.get_mut(&key).unwrap().view.back_to_shelf = false;
                        self.show_shelf(event_loop);
                    } else {
                        self.close_reader(event_loop, key);
                    }
                }
            }
        }
        if revision != self.app.revision() {
            self.redraw_all();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.closing {
            return;
        }
        self.handle_launches(event_loop);
        if self.exit_requested {
            event_loop.set_control_flow(ControlFlow::Wait);
            self.begin_exit();
            return;
        }
        self.check_installer();
        self.dispatch_pending_tasks();
        for key in self.readers.keys().copied().collect::<Vec<_>>() {
            if !self.readers[&key].saving {
                self.with_reader(key, Self::dispatch_pending_tasks);
            }
        }
        if crate::smoke::enabled() {
            if let Some(mut check) = self.window_check.take() {
                match check.advance(self, event_loop) {
                    Err(error) => {
                        self.fatal_error = Some(error);
                        event_loop.exit();
                        return;
                    }
                    Ok(false) => self.window_check = Some(check),
                    Ok(true) => crate::smoke::stage("multi-window-passed"),
                }
            }
            let host = self.readers.values().next().map_or(&self.host, |r| &r.host);
            if let Some(state) = &host.window {
                if let Err(error) = crate::smoke::window_tick(&host.egui_ctx, &state.window) {
                    self.fatal_error = Some(error);
                    event_loop.exit();
                    return;
                }
            }
            match crate::smoke::should_exit() {
                Ok(true) if self.window_check.is_none() => event_loop.exit(),
                Ok(true) => {}
                Err(error) => {
                    self.fatal_error = Some(error);
                    event_loop.exit();
                }
                _ => {}
            }
        }
        self.update_repaint_schedule(event_loop);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some((w, h)) = self.host.last_windowed_size {
            crate::preferences::save_window_size(w, h);
        }
    }
}
