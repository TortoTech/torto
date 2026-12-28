use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
#[cfg(any(target_os = "windows", target_os = "linux"))]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(not(target_os = "windows"))]
use winit::window::Fullscreen;
use winit::window::{Icon, Theme, Window, WindowId};

use super::gpu::WindowRenderer as GpuState;
use super::{SHELF, UserEvent, WindowKey, WindowProxy};
use crate::app::DesktopApp;
use crate::preferences::AppTheme;
use std::collections::BTreeMap;

const INITIAL_WIDTH: u32 = 1200;
const INITIAL_HEIGHT: u32 = 800;
#[cfg(target_os = "windows")]
const FULLSCREEN_COMPOSITOR_OVERSCAN: u32 = 1;
#[cfg(target_os = "windows")]
const IME_SHORTCUT_MODIFIER_RELEASE_GRACE: Duration = Duration::from_millis(300);
fn app_icon() -> Option<Icon> {
    let image = image::load_from_memory(include_bytes!("../../../../assets/windows/torto-256.png"))
        .ok()?
        .into_rgba8();
    let (width, height) = image.dimensions();
    Icon::from_rgba(image.into_raw(), width, height).ok()
}

pub(crate) fn run(
    app: DesktopApp,
    profile: &crate::profile::Profile,
) -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    crate::diagnostics::startup_step("event_loop_ms");
    let proxy = event_loop.create_proxy();
    let instance_server = profile.instance_server();
    if let Some(server) = &instance_server {
        server.attach_proxy(proxy.clone());
    }
    #[cfg(target_os = "macos")]
    let _open_file_handler = rebook_macos_open_file::install({
        let proxy = proxy.clone();
        move |request| {
            use rebook_macos_open_file::AppRequest;
            let _ = proxy.send_event(match request {
                AppRequest::Open(path) => UserEvent::OpenBook(path),
                AppRequest::Reopen => UserEvent::ActivateInstance,
                AppRequest::Quit => UserEvent::Quit,
            });
        }
    })?;
    #[cfg(target_os = "macos")]
    let _memory_pressure = rebook_macos_open_file::MemoryPressureMonitor::new({
        let proxy = proxy.clone();
        move || {
            let _ = proxy.send_event(UserEvent::MemoryPressure);
        }
    });
    // egui's Wayland clipboard workers borrow wl_display. Keep the event loop
    // alive until all windows and their workers have been dropped and joined.
    #[cfg(target_os = "linux")]
    let mut event_loop = event_loop;
    let runtime = tokio::runtime::Runtime::new()?;
    crate::diagnostics::startup_step("runtime_ms");
    let mut application = Application::new(app, proxy, runtime, instance_server);
    crate::diagnostics::startup_step("ui_ms");
    #[cfg(target_os = "linux")]
    winit::platform::run_on_demand::EventLoopExtRunOnDemand::run_app_on_demand(
        &mut event_loop,
        &mut application,
    )?;
    #[cfg(not(target_os = "linux"))]
    event_loop.run_app(&mut application)?;
    if let Some(error) = application.fatal_error {
        return Err(error.into());
    }
    Ok(())
}

fn clear_color() -> wgpu::Color {
    let background = crate::ui::palette().background;
    wgpu::Color {
        r: f64::from(background.r()) / 255.0,
        g: f64::from(background.g()) / 255.0,
        b: f64::from(background.b()) / 255.0,
        a: 1.0,
    }
}

#[cfg(target_os = "windows")]
fn native_background_color() -> [u8; 3] {
    let background = crate::ui::palette().background;
    [background.r(), background.g(), background.b()]
}

fn toggle_fullscreen(state: &mut WindowState) {
    #[cfg(target_os = "windows")]
    {
        if let Some(placement) = state.windowed_placement.take() {
            state.window.set_decorations(true);
            state.native_frame.set_fullscreen(false);
            state.native_frame.restore_placement(&placement.native);
        } else {
            let Some(monitor) = state.window.current_monitor() else {
                return;
            };
            let Ok(native) = state.native_frame.save_placement() else {
                return;
            };
            let placement = WindowedPlacement { native };
            if state.window.is_maximized() {
                state.window.set_maximized(false);
            }
            // Do not call winit's set_fullscreen on Windows. Besides changing the
            // border and bounds it registers a taskbar/DWM fullscreen window. That
            // special compositor path can invalidate a wgpu flip-model surface when
            // an IME candidate window appears, producing a black frame while typing.
            let (position, size) = compositor_fullscreen_bounds(monitor.position(), monitor.size());
            state.native_frame.set_fullscreen(true);
            state.window.set_decorations(false);
            state.window.set_outer_position(position);
            let _ = state.window.request_inner_size(size);
            state.windowed_placement = Some(placement);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let fullscreen = state
            .window
            .fullscreen()
            .is_none()
            .then_some(Fullscreen::Borderless(None));
        state.window.set_fullscreen(fullscreen);
    }
    state.window.request_redraw();
}

#[cfg(target_os = "windows")]
fn sync_window_chrome(state: &WindowState, ctx: &egui::Context) {
    use crate::app::window_chrome;
    let fullscreen = state.windowed_placement.is_some();
    window_chrome::set_state(
        ctx,
        window_chrome::WindowState {
            fullscreen,
            maximized: state.window.is_maximized(),
            header_hovered: state.native_frame.header_hovered(),
            hovered_button: state.native_frame.hovered_button(),
            pressed_button: state.native_frame.pressed_button(),
        },
    );
    let geometry = window_chrome::geometry(ctx);
    let scale = ctx.pixels_per_point();
    let physical = |rect: egui::Rect| {
        [
            (rect.left() * scale).round() as i32,
            (rect.top() * scale).round() as i32,
            (rect.right() * scale).round() as i32,
            (rect.bottom() * scale).round() as i32,
        ]
    };
    state
        .native_frame
        .set_layout(rebook_windows_window_background::FrameLayout {
            fullscreen,
            header: geometry.header.map(physical),
            excluded: geometry.excluded.into_iter().map(physical).collect(),
            buttons: geometry.buttons.map(|rect| rect.map(physical)),
            drag_enabled: geometry.drag_enabled,
        });
}

#[cfg(target_os = "windows")]
fn compositor_fullscreen_bounds(
    monitor_position: PhysicalPosition<i32>,
    monitor_size: PhysicalSize<u32>,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let overscan = FULLSCREEN_COMPOSITOR_OVERSCAN;
    let overscan_i32 = i32::try_from(overscan).unwrap_or(0);
    (
        PhysicalPosition::new(
            monitor_position.x.saturating_sub(overscan_i32),
            monitor_position.y.saturating_sub(overscan_i32),
        ),
        PhysicalSize::new(
            monitor_size
                .width
                .saturating_add(overscan.saturating_mul(2)),
            monitor_size
                .height
                .saturating_add(overscan.saturating_mul(2)),
        ),
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_startup_rect(
    requested: LogicalSize<f64>,
    scale: f64,
    work_area: (i32, i32, u32, u32),
) -> (i32, i32, u32, u32) {
    // winit created a decorated HWND. After WindowFrame handles WM_NCCALCSIZE,
    // the client fills the outer rect, so reusing the creation size would add
    // the native frame to the persisted client size on every launch.
    let size = requested.to_physical::<u32>(scale);
    let (left, top, work_width, work_height) = work_area;
    let width = size.width.min(work_width);
    let height = size.height.min(work_height);
    let x = left + ((work_width - width) / 2) as i32;
    let y = top + ((work_height - height) / 2) as i32;
    (x, y, width, height)
}

fn center_window_in_work_area(
    window: &Window,
    event_loop: &ActiveEventLoop,
    _requested: LogicalSize<f64>,
) {
    if window.is_maximized() || window.fullscreen().is_some() {
        return;
    }
    let Some(monitor) = window
        .current_monitor()
        .or_else(|| event_loop.primary_monitor())
        .or_else(|| event_loop.available_monitors().next())
    else {
        return;
    };
    let work_area = monitor_work_area(&monitor);
    #[cfg(target_os = "windows")]
    if let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|h| h.as_raw()) {
        let (x, y, width, height) =
            windows_startup_rect(_requested, window.scale_factor(), work_area);
        rebook_windows_window_background::set_outer_rect(handle.hwnd.get(), x, y, width, height);
        return;
    }
    let (work_left, work_top, work_width, work_height) = work_area;
    let win_size = window.outer_size();
    let inner_size = window.inner_size();
    let frame_w = win_size.width.saturating_sub(inner_size.width);
    let frame_h = win_size.height.saturating_sub(inner_size.height);
    let max_inner_w = work_width.saturating_sub(frame_w).max(1);
    let max_inner_h = work_height.saturating_sub(frame_h).max(1);
    let clamped_inner_w = inner_size.width.min(max_inner_w);
    let clamped_inner_h = inner_size.height.min(max_inner_h);
    if clamped_inner_w != inner_size.width || clamped_inner_h != inner_size.height {
        let _ = window.request_inner_size(PhysicalSize::new(clamped_inner_w, clamped_inner_h));
    }
    let final_outer_w = clamped_inner_w
        .saturating_add(frame_w)
        .min(work_width.max(1));
    let final_outer_h = clamped_inner_h
        .saturating_add(frame_h)
        .min(work_height.max(1));
    let x = work_left + ((work_width as i32) - (final_outer_w as i32)) / 2;
    let y = work_top + ((work_height as i32) - (final_outer_h as i32)) / 2;
    window.set_outer_position(PhysicalPosition::new(x.max(work_left), y.max(work_top)));
}

#[cfg(target_os = "windows")]
fn monitor_work_area(monitor: &winit::monitor::MonitorHandle) -> (i32, i32, u32, u32) {
    use winit::platform::windows::MonitorHandleExtWindows as _;
    if let Some(area) = rebook_windows_window_background::monitor_work_area(monitor.hmonitor()) {
        return area;
    }
    let pos = monitor.position();
    let size = monitor.size();
    (pos.x, pos.y, size.width, size.height)
}

#[cfg(not(target_os = "windows"))]
fn monitor_work_area(monitor: &winit::monitor::MonitorHandle) -> (i32, i32, u32, u32) {
    let pos = monitor.position();
    let size = monitor.size();
    (pos.x, pos.y, size.width, size.height)
}

const fn native_window_theme(theme: AppTheme) -> Option<Theme> {
    match theme {
        AppTheme::System => None,
        AppTheme::Light => Some(Theme::Light),
        AppTheme::Dark => Some(Theme::Dark),
    }
}

#[cfg(any(target_os = "windows", test))]
fn native_shortcut_modifiers_match(
    modifiers: ModifiersState,
    shortcut: egui::KeyboardShortcut,
) -> bool {
    let modifiers = egui::Modifiers {
        alt: modifiers.alt_key(),
        ctrl: modifiers.control_key(),
        shift: modifiers.shift_key(),
        mac_cmd: false,
        command: modifiers.control_key(),
    };
    modifiers.matches_logically(shortcut.modifiers)
}

#[cfg(any(target_os = "windows", test))]
fn native_open_settings_key_matches(
    key_code: KeyCode,
    repeat: bool,
    modifiers: ModifiersState,
    modifiers_were_just_released: bool,
    shortcut: egui::KeyboardShortcut,
) -> bool {
    if key_code != KeyCode::Comma || shortcut.logical_key != egui::Key::Comma || repeat {
        return false;
    }
    native_shortcut_modifiers_match(modifiers, shortcut) || modifiers_were_just_released
}

#[cfg(target_os = "windows")]
fn native_open_settings_shortcut_matches(
    event: &WindowEvent,
    modifiers: ModifiersState,
    modifiers_were_just_released: bool,
    shortcut: egui::KeyboardShortcut,
) -> bool {
    let WindowEvent::KeyboardInput { event, .. } = event else {
        return false;
    };
    let PhysicalKey::Code(key_code) = event.physical_key else {
        return false;
    };
    // WeType 2.1 can suppress comma key-down while still emitting key-up.
    // Do not filter by event.state: opening settings is idempotent, so both
    // the normal key-down and the compatibility key-up are safe to accept.
    native_open_settings_key_matches(
        key_code,
        event.repeat,
        modifiers,
        modifiers_were_just_released,
        shortcut,
    )
}

/// The paste shortcut as egui-winit defines it: Ctrl+V (Cmd+V on macOS),
/// Shift+Insert on Windows, and the dedicated Paste key.
fn is_paste_shortcut(event: &WindowEvent, modifiers: ModifiersState) -> bool {
    let WindowEvent::KeyboardInput { event, .. } = event else {
        return false;
    };
    is_paste_key(
        &event.logical_key,
        event.physical_key,
        event.state,
        event.repeat,
        modifiers,
    )
}

fn is_paste_key(
    logical_key: &Key,
    physical_key: PhysicalKey,
    state: ElementState,
    repeat: bool,
    modifiers: ModifiersState,
) -> bool {
    if state != ElementState::Pressed || repeat {
        return false;
    }
    // Keys the layout does not translate still count through their physical
    // key, matching egui-winit's logical-or-physical fallback.
    let untranslated = matches!(logical_key, Key::Unidentified(_) | Key::Dead(_));
    let character =
        |name: &str| matches!(logical_key, Key::Character(text) if text.eq_ignore_ascii_case(name));
    if *logical_key == Key::Named(NamedKey::Paste) {
        return true;
    }
    let insert = *logical_key == Key::Named(NamedKey::Insert)
        || (untranslated && physical_key == PhysicalKey::Code(KeyCode::Insert));
    if insert {
        return cfg!(target_os = "windows") && modifiers.shift_key();
    }
    let v = character("v") || (untranslated && physical_key == PhysicalKey::Code(KeyCode::KeyV));
    let command = if cfg!(target_os = "macos") {
        modifiers.super_key()
    } else {
        modifiers.control_key()
    };
    v && command
}

struct WindowState {
    occluded: bool,
    #[cfg(target_os = "linux")]
    caption: super::linux::CaptionInput,
    #[cfg(target_os = "windows")]
    native_input: Option<rebook_windows_text_input::TextInput>,
    window: Arc<Window>,
    #[cfg(target_os = "windows")]
    native_background: rebook_windows_window_background::WindowBackground,
    #[cfg(target_os = "windows")]
    native_frame: rebook_windows_window_background::WindowFrame,
    gpu: GpuState,
    egui_state: egui_winit::State,
    #[cfg(target_os = "windows")]
    windowed_placement: Option<WindowedPlacement>,
}

#[cfg(target_os = "windows")]
struct WindowedPlacement {
    native: rebook_windows_window_background::WindowPlacement,
}

struct WindowHost {
    egui_ctx: egui::Context,
    window: Option<WindowState>,
    repaint: super::repaint::RepaintSchedule,
    proxy: WindowProxy,
    modifiers: ModifiersState,
    last_windowed_size: Option<(f64, f64)>,
    close_requested: bool,
    #[cfg(target_os = "windows")]
    open_settings_modifiers_released_at: Option<Instant>,
}

impl WindowHost {
    fn new(app: &DesktopApp, proxy: WindowProxy, runtime: &tokio::runtime::Runtime) -> Self {
        let egui_ctx = egui::Context::default();
        crate::ui::configure(
            &egui_ctx,
            app.interface_typography(),
            app.monospace_font(),
            app.interface_language(),
            runtime.handle(),
        );
        crate::ui::set_theme(&egui_ctx, app.theme());
        crate::ui::apply_visuals(&egui_ctx, &crate::ui::palette());
        let repaint_proxy = proxy.clone();
        egui_ctx.set_request_repaint_callback(move |request| {
            if let Some(when) = Instant::now().checked_add(request.delay) {
                let _ = repaint_proxy.send_event(UserEvent::EguiRepaint {
                    when,
                    cumulative_pass_nr: request.current_cumulative_pass_nr,
                    viewport_id: request.viewport_id,
                });
            }
        });
        Self {
            egui_ctx,
            window: None,
            repaint: Default::default(),
            proxy,
            modifiers: Default::default(),
            last_windowed_size: None,
            close_requested: false,
            #[cfg(target_os = "windows")]
            open_settings_modifiers_released_at: None,
        }
    }

    fn schedule(&mut self, now: Instant) -> Option<Instant> {
        let current = self.egui_ctx.cumulative_pass_nr_for(egui::ViewportId::ROOT);
        let state = self.window.as_mut()?;
        state.gpu.cleanup_if_due();
        if self.repaint.take_due(now, current) && !state.occluded {
            state.window.request_redraw();
        }
        self.repaint
            .next_deadline(current)
            .into_iter()
            .chain(state.gpu.cleanup_deadline())
            .min()
    }
}

struct ShelfReader {
    book_id: String,
    saving: bool,
    hide_after_save: bool,
    reactivate: bool,
}

struct ReaderWindow {
    book_id: String,
    host: WindowHost,
    view: Box<crate::app::WindowView>,
    pane: Box<crate::shelf::ReaderPane>,
    saving: bool,
    reactivate: bool,
}

struct Application {
    closing: bool,
    exit_requested: bool,
    instance_server: Option<Arc<crate::instance::InstanceServer>>,
    app: DesktopApp,
    host: WindowHost,
    shelf_reader: Option<ShelfReader>,
    readers: BTreeMap<WindowKey, ReaderWindow>,
    next_key: WindowKey,
    shelf_hidden: bool,
    #[cfg(target_os = "linux")]
    detached_shelf: Option<GpuState>,
    window_check: Option<window_check::WindowCheck>,
    fatal_error: Option<String>,
    runtime: tokio::runtime::Runtime,
}

impl Application {
    fn restore_and_focus(&self) {
        let Some(state) = &self.host.window else {
            return;
        };
        #[cfg(target_os = "windows")]
        if let Ok(handle) = state.window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            rebook_windows_window_background::instance::restore_and_focus_window(win32.hwnd.get());
            return;
        }
        #[cfg(target_os = "linux")]
        if let Ok(handle) = state.window.window_handle()
            && matches!(handle.as_raw(), RawWindowHandle::Wayland(_))
        {
            if !state.window.has_focus() {
                state.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            }
            return;
        }
        state.window.set_minimized(false);
        state.window.focus_window();
    }

    fn begin_exit(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        if let Some((w, h)) = self.host.last_windowed_size {
            crate::preferences::save_window_size(w, h);
        }
        let save = self.all_save_job();
        let task = self.app.shutdown_sync();
        let proxy = self.host.proxy.clone();
        self.runtime.spawn(async move {
            let saved = tokio::task::spawn_blocking(save)
                .await
                .map_err(|err| err.to_string())
                .and_then(|r| r);
            if saved.is_ok() {
                if let Some(task) = task {
                    // Persisted quota gates still apply; never wait for a file download on exit.
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        crate::sync::run_sync(
                            task.settings,
                            task.password,
                            Vec::new(),
                            task.mode,
                            |_| {},
                        ),
                    )
                    .await;
                }
            }
            let _ = proxy.send_event(UserEvent::ExitReady(saved));
        });
    }
    fn new(
        app: DesktopApp,
        proxy: EventLoopProxy<UserEvent>,
        runtime: tokio::runtime::Runtime,
        instance_server: Option<Arc<crate::instance::InstanceServer>>,
    ) -> Self {
        if crate::smoke::enabled() {
            let smoke_proxy = proxy.clone();
            runtime.spawn(async move {
                let mut ticks = tokio::time::interval(Duration::from_millis(100));
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                // Startup observation needs real frames after the UI becomes
                // idle. A finite external wake also survives unrelated egui
                // passes and native events that cancel a WaitUntil timer.
                for _ in 0..=600 {
                    ticks.tick().await;
                    if smoke_proxy
                        .send_event(UserEvent::RepaintAfter(Duration::ZERO))
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
        Self {
            instance_server,
            host: WindowHost::new(
                &app,
                WindowProxy {
                    key: SHELF,
                    global: proxy,
                },
                &runtime,
            ),
            app,
            shelf_reader: None,
            readers: BTreeMap::new(),
            next_key: SHELF,
            shelf_hidden: false,
            #[cfg(target_os = "linux")]
            detached_shelf: None,
            window_check: window_check::WindowCheck::from_env(),
            fatal_error: None,
            runtime,
            closing: false,
            exit_requested: false,
        }
    }

    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        title: &str,
        shared: Option<super::gpu::SharedRenderer>,
    ) -> Result<(), String> {
        let (initial_width, initial_height) = crate::preferences::load_window_size()
            .unwrap_or((f64::from(INITIAL_WIDTH), f64::from(INITIAL_HEIGHT)));
        let initial_size = LogicalSize::new(initial_width, initial_height);
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_window_icon(app_icon())
            .with_theme(native_window_theme(self.app.theme()))
            .with_inner_size(initial_size)
            .with_min_inner_size(LogicalSize::new(720_u32, 520_u32));
        #[cfg(target_os = "macos")]
        let attributes = {
            use winit::platform::macos::WindowAttributesExtMacOS as _;
            attributes
                .with_title_hidden(true)
                .with_titlebar_transparent(true)
                .with_fullsize_content_view(true)
        };
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows as _;

            // Windows can display unspecified client pixels as soon as a visible
            // HWND is created, while adapter/device initialization still takes
            // place. Install the themed native background and prepare the GPU
            // before exposing the window to DWM.
            attributes.with_taskbar_icon(app_icon()).with_visible(false)
        };
        #[cfg(target_os = "linux")]
        let attributes = super::linux::attributes(event_loop, attributes);
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                return Err(error.to_string());
            }
        };
        crate::smoke::stage("window-created");
        crate::diagnostics::startup_step("window_ms");
        #[cfg(target_os = "windows")]
        let (native_background, native_frame) = {
            let hwnd = match window.window_handle().map(|handle| handle.as_raw()) {
                Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
                Ok(_) => {
                    return Err("当前窗口没有可用的 Win32 句柄".to_owned());
                }
                Err(error) => {
                    return Err(error.to_string());
                }
            };
            match rebook_windows_window_background::WindowBackground::install(
                hwnd,
                native_background_color(),
            ) {
                Ok(background) => {
                    match rebook_windows_window_background::WindowFrame::install(hwnd) {
                        Ok(frame) => (background, frame),
                        Err(error) => {
                            return Err(error.to_string());
                        }
                    }
                }
                Err(error) => {
                    return Err(error.to_string());
                }
            }
        };
        center_window_in_work_area(&window, event_loop, initial_size);
        if shared.is_some()
            && let Ok(pos) = window.outer_position()
        {
            let delta = ((1 + self.readers.len() % 5) as f64 * 22.0 * window.scale_factor()) as i32;
            window.set_outer_position(PhysicalPosition::new(pos.x + delta, pos.y + delta));
        }
        #[cfg(target_os = "macos")]
        self.host.egui_ctx.data_mut(|data| {
            data.insert_temp(egui::Id::unique("native-window-id"), u64::from(window.id()));
        });
        let egui_state = egui_winit::State::new(
            self.host.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            None,
            window.theme(),
            None,
        );
        #[cfg(target_os = "linux")]
        let restored = if self.host.proxy.key == SHELF && let Some(gpu) = &mut self.detached_shelf {
            gpu.attach_surface(window.clone())?;
            self.detached_shelf.take()
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        let restored: Option<GpuState> = None;
        let mut gpu = match (restored, shared) {
            (Some(gpu), _) => gpu,
            (None, Some(shared)) => match GpuState::for_reader(window.clone(), shared) {
                Ok(gpu) => gpu,
                Err(error) => {
                    tracing::warn!(%error, "using a dedicated GPU adapter for this window");
                    pollster::block_on(GpuState::new(window.clone()))?
                }
            },
            (None, None) => pollster::block_on(GpuState::new(window.clone()))?,
        };
        gpu.set_clear_color(clear_color());
        #[cfg(target_os = "windows")]
        let native_input = match rebook_windows_text_input::TextInput::new(window.clone()) {
            Ok(input) => Some(input),
            Err(error) => {
                tracing::warn!(%error, "TSF unavailable; retaining legacy IME input");
                None
            }
        };
        let state = WindowState {
            occluded: false,
            #[cfg(target_os = "linux")]
            caption: Default::default(),
            #[cfg(target_os = "windows")]
            native_input,
            window,
            #[cfg(target_os = "windows")]
            native_background,
            #[cfg(target_os = "windows")]
            native_frame,
            gpu,
            egui_state,
            #[cfg(target_os = "windows")]
            windowed_placement: None,
        };
        #[cfg(target_os = "windows")]
        let state = {
            let mut state = state;
            state.window.set_visible(true);
            let size = state.window.inner_size();
            crate::diagnostics::log(
                "window.startup_reveal",
                &[
                    crate::diagnostics::Field::U64("width", u64::from(size.width)),
                    crate::diagnostics::Field::U64("height", u64::from(size.height)),
                ],
            );
            // Present synchronously in the same handler that reveals the HWND.
            // The queued redraw covers drivers that initially report the surface
            // as occluded during the visibility transition.
            Self::render_window_state(&mut state, &mut self.app, &self.host.egui_ctx);
            state.window.request_redraw();
            state
        };
        #[cfg(not(target_os = "windows"))]
        let state = {
            state.window.request_redraw();
            state
        };
        self.host.window = Some(state);
        Ok(())
    }

    fn dispatch_pending_tasks(&mut self) {
        // Sending a delayed event from about_to_wait wakes the loop immediately,
        // which would enqueue the same event again until the deadline expires.
        if !self.closing
            && let Some(deadline) = self
                .app
                .spawn_pending_tasks(&self.runtime, &self.host.proxy)
        {
            self.host.repaint.external(deadline);
        }
    }

    fn update_repaint_schedule(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let deadline = self
            .host
            .schedule(now)
            .into_iter()
            .chain(
                self.readers
                    .values_mut()
                    .filter_map(|r| r.host.schedule(now)),
            )
            .min();
        event_loop.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn render_window_state(
        state: &mut WindowState,
        app: &mut DesktopApp,
        egui_ctx: &egui::Context,
    ) {
        if state.occluded {
            return;
        }
        #[cfg(target_os = "windows")]
        sync_window_chrome(state, egui_ctx);
        if let Err(error) = state.gpu.render(
            &state.window,
            app,
            egui_ctx,
            &mut state.egui_state,
            #[cfg(target_os = "windows")]
            &mut state.native_input,
        ) {
            tracing::warn!(%error, "failed to present resized window frame");
            state.window.request_redraw();
        }
        #[cfg(target_os = "windows")]
        sync_window_chrome(state, egui_ctx);
    }
}

impl Application {
    fn handle_pressure(&mut self) {
        self.app.release_unused_pdf_fonts();
        if let Some(state) = &mut self.host.window {
            state.gpu.reader_memory_warning();
            state
                .gpu
                .release_offscreen_covers(&mut self.app, &self.host.egui_ctx);
        }
    }

    fn handle_user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let sync_callback = match &event {
            UserEvent::ShelfSync(_) => Some("sync.complete"),
            UserEvent::ShelfSyncProgress(_) => Some("sync.progress"),
            _ => None,
        };
        let callback_started = Instant::now();
        match event {
            #[cfg(target_os = "macos")]
            UserEvent::MemoryPressure => {
                self.memory_warning(event_loop);
                return;
            }
            UserEvent::ForWindow(..) | UserEvent::ReaderSaved(..) => unreachable!(),
            UserEvent::Fonts(message) => self.app.complete_fonts(message, &self.host.egui_ctx),
            UserEvent::CustomFontsImported(message) => self
                .app
                .complete_custom_fonts_imported(message, &self.host.egui_ctx),
            UserEvent::RepaintAfter(delay) => {
                if crate::smoke::enabled() && self.host.proxy.key == SHELF {
                    for reader in self.readers.values_mut() {
                        reader.host.repaint.external(Instant::now());
                    }
                }
                if let Some(when) = Instant::now().checked_add(delay) {
                    self.host.repaint.external(when);
                }
                return;
            }
            UserEvent::EguiRepaint {
                when,
                cumulative_pass_nr,
                viewport_id,
            } => {
                if viewport_id == egui::ViewportId::ROOT {
                    let current = self.host.egui_ctx.cumulative_pass_nr_for(viewport_id);
                    self.host.repaint.egui(when, cumulative_pass_nr, current);
                }
                return;
            }
            #[cfg(target_os = "macos")]
            UserEvent::Quit => {
                self.exit_requested = true;
                return;
            }
            UserEvent::ExitReady(Ok(())) => {
                if let Some(server) = &self.instance_server {
                    server.stop_accepting();
                }
                event_loop.exit();
                return;
            }
            UserEvent::ExitReady(Err(error)) => {
                self.closing = false;
                self.exit_requested = false;
                self.app.report_open_error(error);
                self.show_shelf(event_loop);
            }
            UserEvent::CloudResume { account, offer } => {
                self.app.complete_cloud_resume(account, offer)
            }
            UserEvent::CloudResumeAccepted { account, offer } => {
                self.app.accept_cloud_resume(account, offer)
            }
            UserEvent::ShelfSyncCheck(message) => {
                if !self.app.complete_shelf_sync_check(message) {
                    return;
                }
            }
            UserEvent::ActivateInstance => {
                self.show_shelf(event_loop);
            }
            UserEvent::OpenBook(path) => {
                self.app.open_book(&path);
            }
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            UserEvent::Update(message) => self.app.complete_update(message),
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            UserEvent::UpdatePrepared { request, result } => match result {
                Ok(()) => {
                    if let Some(server) = &self.instance_server {
                        server.stop_accepting();
                    }
                    event_loop.exit();
                }
                Err(error) => {
                    self.app.report_update_install_error(request, error);
                    if let Some(state) = &self.host.window {
                        state.window.request_redraw();
                    }
                }
            },
            UserEvent::Feedback(message) => self.app.complete_feedback(message),
            UserEvent::FeedbackImages(message) => self.app.complete_feedback_images(message),
            UserEvent::FeedbackPreview(message) => self.app.complete_feedback_preview(message),
            UserEvent::ShelfImport(message) => self.app.complete_shelf_import(message),
            UserEvent::ShelfOpen(message) => self.app.complete_shelf_open(message, &self.runtime),
            UserEvent::ShelfOpenHeader(message) => self.app.complete_shelf_open_header(message),
            UserEvent::ReaderRendererReady(message) => {
                if let Some(state) = self.host.window.as_mut() {
                    state
                        .gpu
                        .complete_prewarm(message, self.app.reader_expected(), &self.runtime);
                } else {
                    self.runtime.spawn_blocking(move || drop(message));
                }
            }
            UserEvent::ShelfSyncProgress(message) => self.app.update_shelf_sync_progress(message),
            UserEvent::ShelfSync(message) => self.app.complete_shelf_sync(message),
            UserEvent::SettingsCredentials(message) => {
                self.app.complete_settings_credentials(message)
            }
            UserEvent::SettingsProviderModels(message) => {
                self.app.complete_settings_provider_models(message);
            }
            UserEvent::ReaderSearch(message) => self.app.complete_reader_search(message),
            UserEvent::ReaderChatStream(message) => self.app.update_reader_chat_stream(message),
            UserEvent::ReaderChat(message) => self.app.complete_reader_chat(message),
            UserEvent::ReaderChatPaste(message) => self.app.complete_chat_paste(message),
            UserEvent::ReaderTranslation(message) => self.app.complete_reader_translation(message),
            UserEvent::ReaderTocTranslation(message) => {
                self.app.complete_reader_toc_translation(message);
            }
            UserEvent::ReaderPdfToc(message) => self.app.complete_reader_pdf_toc(message),
            UserEvent::ReaderPdfOcr(message) => self.app.complete_reader_pdf_ocr(message),
            UserEvent::ReaderPdfFonts(message) => self.app.complete_reader_pdf_fonts(message),
            UserEvent::ReaderPdfOriginal(message) => self.app.complete_reader_pdf_original(message),
            UserEvent::ReaderPdfNative(message) => self.app.complete_reader_pdf_native(message),
        }
        if let Some(callback) = sync_callback
            && callback_started.elapsed() >= Duration::from_millis(100)
        {
            crate::diagnostics::log(
                "window.slow_sync_callback",
                &[
                    crate::diagnostics::Field::Text("callback", callback),
                    crate::diagnostics::Field::U64(
                        "elapsed_ms",
                        callback_started.elapsed().as_millis() as u64,
                    ),
                ],
            );
        }
        // Worker admission is independent of rendering: minimized windows do not draw.
        self.dispatch_pending_tasks();
        if let Some(window) = &self.host.window {
            window.window.request_redraw();
        }
    }

    fn handle_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(state) = self.host.window.as_mut() else {
            return;
        };
        if state.window.id() != window_id {
            return;
        }
        #[cfg(target_os = "windows")]
        {
            let open_settings_shortcut = self.app.open_settings_shortcut();
            if let WindowEvent::ModifiersChanged(modifiers) = &event {
                let matched_before =
                    native_shortcut_modifiers_match(self.host.modifiers, open_settings_shortcut);
                self.host.modifiers = modifiers.state();
                let matches_now =
                    native_shortcut_modifiers_match(self.host.modifiers, open_settings_shortcut);
                if open_settings_shortcut.logical_key == egui::Key::Comma
                    && open_settings_shortcut.modifiers != egui::Modifiers::NONE
                    && matched_before
                    && !matches_now
                {
                    self.host.open_settings_modifiers_released_at = Some(Instant::now());
                } else if matches_now {
                    self.host.open_settings_modifiers_released_at = None;
                }
            }
            let modifiers_were_just_released = self
                .host
                .open_settings_modifiers_released_at
                .is_some_and(|released_at| {
                    released_at.elapsed() <= IME_SHORTCUT_MODIFIER_RELEASE_GRACE
                });
            if self.host.open_settings_modifiers_released_at.is_some()
                && !modifiers_were_just_released
            {
                self.host.open_settings_modifiers_released_at = None;
            }
            if native_open_settings_shortcut_matches(
                &event,
                self.host.modifiers,
                modifiers_were_just_released,
                open_settings_shortcut,
            ) {
                // Handle this before egui so WeType's missing key-down can fall
                // back to the physical comma key-up event.
                self.app.open_settings();
                self.host.open_settings_modifiers_released_at = None;
                state.window.request_redraw();
            }
        }
        #[cfg(not(target_os = "windows"))]
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.host.modifiers = modifiers.state();
        }
        if is_paste_shortcut(&event, self.host.modifiers) && self.app.feedback_accepts_paste() {
            self.app.paste_feedback_images();
            state.window.request_redraw();
        } else if is_paste_shortcut(&event, self.host.modifiers)
            && self.app.chat_composer_accepts_paste(&self.host.egui_ctx)
        {
            self.app.paste_chat_images(&self.runtime, &self.host.proxy);
            state.window.request_redraw();
            // Keep egui's ordinary text paste. The clipboard is read here, on
            // the same thread egui-winit reads it on, and the worker only
            // decodes what that read captured.
        }
        #[cfg(target_os = "linux")]
        if state.caption.handle(&state.window, &self.host.egui_ctx, &event) {
            return;
        }
        let response = state.egui_state.on_window_event(&state.window, &event);
        // RedrawRequested is already being serviced below. egui-winit marks
        // it as needing paint, but requesting another frame here creates a
        // perpetual render loop even when egui has no pending repaint.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            state.window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => self.host.close_requested = true,
            WindowEvent::Focused(focused) => {
                self.app.sync_lifecycle(focused);
                #[cfg(target_os = "windows")]
                if let Some(native) = &mut state.native_input {
                    native.set_focused(focused);
                }
                let size = state.window.inner_size();
                crate::diagnostics::log(
                    "window.focus",
                    &[
                        crate::diagnostics::Field::Bool("focused", focused),
                        crate::diagnostics::Field::U64("width", u64::from(size.width)),
                        crate::diagnostics::Field::U64("height", u64::from(size.height)),
                    ],
                );
                self.app
                    .log_reader_diagnostics("window.focus.reader", Some(focused));
                if focused {
                    state.window.request_redraw();
                }
            }
            WindowEvent::Occluded(occluded) => {
                state.occluded = occluded;
                state
                    .gpu
                    .reader_visibility(occluded || !super::gpu::window_can_render(&state.window));
                if occluded {
                    state
                        .gpu
                        .release_offscreen_covers(&mut self.app, &self.host.egui_ctx);
                } else {
                    state.window.request_redraw();
                }
                crate::diagnostics::log(
                    "window.occluded",
                    &[crate::diagnostics::Field::Bool("occluded", occluded)],
                );
                self.app
                    .log_reader_diagnostics("window.occluded.reader", None);
            }
            WindowEvent::Resized(size) => {
                let minimized = state.window.is_minimized() == Some(true);
                let hidden = minimized || size.width == 0 || size.height == 0;
                state.gpu.reader_visibility(state.occluded || hidden);
                if hidden {
                    state
                        .gpu
                        .release_offscreen_covers(&mut self.app, &self.host.egui_ctx);
                    crate::diagnostics::log(
                        "window.minimize",
                        &[
                            crate::diagnostics::Field::Bool("observed", minimized),
                            crate::diagnostics::Field::U64("width", u64::from(size.width)),
                            crate::diagnostics::Field::U64("height", u64::from(size.height)),
                        ],
                    );
                } else if !state.window.is_maximized() && state.window.fullscreen().is_none() {
                    #[cfg(target_os = "windows")]
                    let is_custom_fullscreen = state.windowed_placement.is_some();
                    #[cfg(not(target_os = "windows"))]
                    let is_custom_fullscreen = false;
                    if !is_custom_fullscreen {
                        let scale = state.window.scale_factor().max(0.5);
                        let logical_w = f64::from(size.width) / scale;
                        let logical_h = f64::from(size.height) / scale;
                        let fills_monitor = state.window.current_monitor().is_some_and(|m| {
                            let mon_w = f64::from(m.size().width) / scale;
                            let mon_h = f64::from(m.size().height) / scale;
                            logical_w >= mon_w - 80.0 && logical_h >= mon_h - 160.0
                        });
                        if !fills_monitor {
                            self.host.last_windowed_size = Some((logical_w, logical_h));
                        }
                    }
                }
                state.gpu.resize(size);
                // Keep Windows' synchronous resize presentation, but compose
                // current chrome and the retained body in a single frame.
                Self::render_window_state(state, &mut self.app, &self.host.egui_ctx);
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                state.gpu.resize(state.window.inner_size());
                Self::render_window_state(state, &mut self.app, &self.host.egui_ctx);
            }
            WindowEvent::RedrawRequested => {
                self.host.repaint.on_redraw(
                    Instant::now(),
                    self.host
                        .egui_ctx
                        .cumulative_pass_nr_for(egui::ViewportId::ROOT),
                );
                if state.occluded || !super::gpu::window_can_render(&state.window) {
                    return;
                }
                #[cfg(target_os = "windows")]
                sync_window_chrome(state, &self.host.egui_ctx);
                if let Err(error) = state.gpu.render(
                    &state.window,
                    &mut self.app,
                    &self.host.egui_ctx,
                    &mut state.egui_state,
                    #[cfg(target_os = "windows")]
                    &mut state.native_input,
                ) {
                    crate::diagnostics::log(
                        "render.fatal",
                        &[
                            crate::diagnostics::Field::Usize("error_chars", error.chars().count()),
                            crate::diagnostics::Field::Detail("error", &error),
                            crate::diagnostics::Field::U64(
                                "width",
                                u64::from(state.window.inner_size().width),
                            ),
                            crate::diagnostics::Field::U64(
                                "height",
                                u64::from(state.window.inner_size().height),
                            ),
                        ],
                    );
                    self.fatal_error = Some(error);
                    event_loop.exit();
                } else {
                    #[cfg(target_os = "windows")]
                    sync_window_chrome(state, &self.host.egui_ctx);
                    #[cfg(not(target_os = "macos"))]
                    if crate::app::window_chrome::take_close_request(&self.host.egui_ctx) {
                        self.host.close_requested = true;
                    }
                    // A theme switch lands during render; keep the surface
                    // clear color in step for the next frame.
                    state.gpu.set_clear_color(clear_color());
                    #[cfg(target_os = "windows")]
                    state.native_background.set_color(native_background_color());
                    if self.app.take_fullscreen_toggle_request() {
                        toggle_fullscreen(state);
                    }
                    state
                        .gpu
                        .prewarm_reader(&self.app, &self.runtime, &self.host.proxy);
                    self.dispatch_pending_tasks();
                }
            }
            _ => {}
        }
    }

    fn check_installer(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(request) = self.app.take_update_install_request() {
            let save = self.all_save_job();
            let proxy = self.host.proxy.clone();
            self.runtime.spawn_blocking(move || {
                use crate::updater::{linux, UpdateTaskMessage};
                let event = match save().and_then(|()| linux::install(&request.update)) {
                    Ok(linux::Outcome::Restart) => UserEvent::UpdatePrepared { request, result: Ok(()) },
                    Ok(linux::Outcome::External) => UserEvent::Update(UpdateTaskMessage::LinuxOpened(request.update)),
                    Err(error) => UserEvent::UpdatePrepared { request, result: Err(error) },
                };
                let _ = proxy.send_event(event);
            });
        }
        #[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
        {
            crate::updater::macos::confirm_health(&self.runtime);
            if let Some(request) = self.app.take_update_install_request() {
                let save = self.all_save_job();
                let proxy = self.host.proxy.clone();
                self.runtime.spawn_blocking(move || {
                    let result = crate::updater::macos::prepare(&request.update, save);
                    let _ = proxy.send_event(UserEvent::UpdatePrepared { request, result });
                });
            }
        }
        #[cfg(target_os = "windows")]
        {
            crate::updater::portable::confirm_health(&self.runtime);
            if let Some(request) = self.app.take_update_install_request() {
                let save = self.all_save_job();
                let proxy = self.host.proxy.clone();
                self.runtime.spawn_blocking(move || {
                    let result =
                        save().and_then(|()| crate::updater::launch_installer_after_exit(&request));
                    let _ = proxy.send_event(UserEvent::UpdatePrepared { request, result });
                });
            }
        }
    }
}

#[path = "window_check.rs"]
mod window_check;
#[path = "windows.rs"]
mod windows;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_shortcuts_match_what_egui_winit_swallows() {
        let pressed = ElementState::Pressed;
        let released = ElementState::Released;
        let key = |text: &str| -> Key { Key::Character(text.into()) };
        let v = PhysicalKey::Code(KeyCode::KeyV);
        let command = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        let shift = ModifiersState::SHIFT;
        let none = ModifiersState::empty();

        assert!(is_paste_key(&key("v"), v, pressed, false, command));
        assert!(is_paste_key(&key("V"), v, pressed, false, command));
        assert!(is_paste_key(
            &Key::Named(NamedKey::Paste),
            PhysicalKey::Code(KeyCode::F13),
            pressed,
            false,
            none,
        ));
        #[cfg(target_os = "windows")]
        assert!(is_paste_key(
            &Key::Named(NamedKey::Insert),
            PhysicalKey::Code(KeyCode::Insert),
            pressed,
            false,
            shift,
        ));
        // Anything else keeps its normal meaning, so egui still sees it.
        assert!(!is_paste_key(&key("v"), v, pressed, false, none));
        assert!(!is_paste_key(&key("v"), v, released, false, command));
        assert!(!is_paste_key(&key("v"), v, pressed, true, command));
        assert!(!is_paste_key(
            &key("c"),
            PhysicalKey::Code(KeyCode::KeyC),
            pressed,
            false,
            command,
        ));
        // A layout that translates the key elsewhere keeps that meaning.
        assert!(!is_paste_key(&key("x"), v, pressed, false, command));
        // An untranslated key still counts through its physical position.
        assert!(is_paste_key(&Key::Dead(None), v, pressed, false, command));
    }

    #[test]
    fn windows_startup_preserves_client_size_across_restarts() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut saved = LogicalSize::new(1000.0, 720.0);
            let expected = saved.to_physical::<u32>(scale);
            for _ in 0..5 {
                let (_, _, width, height) = windows_startup_rect(saved, scale, (0, 0, 2560, 1600));
                let client = PhysicalSize::new(width, height);
                assert_eq!(client, expected);
                saved = client.to_logical(scale);
            }
        }
    }

    #[test]
    fn windows_startup_clamps_and_centers_on_the_target_work_area() {
        assert_eq!(
            windows_startup_rect(
                LogicalSize::new(1000.0, 720.0),
                1.25,
                (-1600, 40, 1600, 860)
            ),
            (-1425, 40, 1250, 860)
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn compositor_fullscreen_overscans_the_monitor_by_one_pixel() {
        assert_eq!(
            compositor_fullscreen_bounds(
                PhysicalPosition::new(100, -200),
                PhysicalSize::new(2560, 1440),
            ),
            (
                PhysicalPosition::new(99, -201),
                PhysicalSize::new(2562, 1442),
            )
        );
    }

    #[test]
    fn initial_window_theme_matches_the_app_theme() {
        assert_eq!(native_window_theme(AppTheme::System), None);
        assert_eq!(native_window_theme(AppTheme::Light), Some(Theme::Light));
        assert_eq!(native_window_theme(AppTheme::Dark), Some(Theme::Dark));
    }

    #[test]
    fn native_comma_shortcut_bypasses_ime_processed_logical_keys() {
        let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::CTRL, egui::Key::Comma);
        let modifiers = ModifiersState::CONTROL;

        assert!(native_open_settings_key_matches(
            KeyCode::Comma,
            false,
            modifiers,
            false,
            shortcut,
        ));
        assert!(!native_open_settings_key_matches(
            KeyCode::Period,
            false,
            modifiers,
            false,
            shortcut,
        ));
        assert!(!native_open_settings_key_matches(
            KeyCode::Comma,
            false,
            ModifiersState::empty(),
            false,
            shortcut,
        ));
        assert!(native_open_settings_key_matches(
            KeyCode::Comma,
            false,
            ModifiersState::empty(),
            true,
            shortcut,
        ));
        assert!(!native_open_settings_key_matches(
            KeyCode::Period,
            false,
            ModifiersState::empty(),
            true,
            shortcut,
        ));
    }

    #[test]
    fn installer_keeps_shortcut_icons_and_remembers_the_install_location() {
        let wix = include_str!("../../wix/main.wxs");
        assert_eq!(wix.matches("Icon='ProductIcon.exe'").count(), 2);
        assert!(wix.contains("<Property Id='APPLICATIONFOLDER' Secure='yes'>"));
        assert!(wix.contains("Id='PreviousApplicationFolder'"));
        assert!(wix.contains("Id='LegacyApplicationFolder'"));
        assert!(wix.contains("Value='[LEGACYAPPLICATIONFOLDER]'"));
        assert!(wix.contains("Value='[APPLICATIONFOLDER]'"));
        assert!(wix.contains("<ComponentRef Id='InstallLocationRegistry'/>"));
    }

    #[test]
    fn installer_registers_supported_books_with_windows_default_apps() {
        let wix = include_str!("../../wix/main.wxs");

        assert!(wix.contains("Key='Software\\RegisteredApplications'"));
        assert!(wix.contains("Value='Software\\TortoTech\\Torto\\Capabilities'"));
        assert!(wix.contains("<ComponentRef Id='FileAssociations'/>"));
        assert!(wix.contains("Id='FileAssociationsFeature'"));
        assert!(wix.contains("Title='E-book file associations'"));
        assert!(wix.contains("Value='&quot;[APPLICATIONFOLDER]torto.exe&quot; &quot;%1&quot;'"));
        for extension in [
            "epub", "mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit", "txt", "md", "markdown", "mdz", "pdf",
        ] {
            assert!(
                wix.contains(&format!(
                    "Name='.{extension}' Type='string' Value='Torto.Book'"
                )),
                "missing default-app capability for .{extension}"
            );
            assert!(
                wix.contains(&format!("Key='.{extension}\\OpenWithProgids'")),
                "missing Open With registration for .{extension}"
            );
        }
    }

    #[test]
    fn installer_brand_and_desktop_shortcut_are_configurable() {
        let wix = include_str!("../../wix/main.wxs");
        let license = include_str!("../../../../LICENSE");
        let installer_license = include_str!("../../wix/License.rtf");

        assert!(wix.contains("Manufacturer='TortoTech'"));
        assert!(!wix.contains("Manufacturer='L-Chris'"));
        assert!(wix.contains("Id='DesktopShortcutFeature'"));
        assert!(wix.contains("Title='Desktop shortcut'"));
        assert!(wix.contains("<ComponentRef Id='DesktopShortcutComponent'/>"));
        assert!(wix.contains("<Directory Id='DesktopFolder'>"));
        assert!(!wix.contains("<Directory Id='CommonDesktopFolder'"));
        let desktop_shortcut = wix
            .split("<Component Id='DesktopShortcutComponent'")
            .nth(1)
            .and_then(|component| component.split("</Component>").next())
            .expect("desktop shortcut component");
        assert!(desktop_shortcut.contains("Root='HKCU'"));
        assert!(desktop_shortcut.contains("Key='Software\\TortoTech\\Torto'"));
        assert!(desktop_shortcut.contains("Name='DesktopShortcut'"));
        assert_eq!(wix.matches("Absent='allow'").count(), 2);
        assert!(wix.contains("MigrateFeatures='yes'"));
        assert!(license.contains("Copyright (c) 2026 TortoTech"));
        assert!(installer_license.contains("Copyright (c) 2026 TortoTech"));
        for text in [license, installer_license] {
            assert!(text.contains("SPDX-License-Identifier: AGPL-3.0-only"));
            assert!(text.contains("GNU AFFERO GENERAL PUBLIC LICENSE"));
            assert!(text.contains("13. Remote Network Interaction"));
        }
    }

    #[test]
    fn macos_bundle_declares_supported_book_document_types() {
        let manifest = include_str!("../../Cargo.toml");
        let document_types = include_str!("../../../../assets/macos/document-types.plist");

        assert!(manifest.contains("osx_info_plist_exts = [\"assets/macos/document-types.plist\"]"));
        assert!(document_types.contains("<key>CFBundleDocumentTypes</key>"));
        assert!(document_types.contains("<string>org.idpf.epub-container</string>"));
        assert!(document_types.contains("<string>com.adobe.pdf</string>"));
        assert!(document_types.contains("<string>public.plain-text</string>"));
        for extension in ["mobi", "azw", "azw3", "fb2", "fbz", "cbz", "chm", "lit"] {
            assert!(
                document_types.contains(&format!("<string>{extension}</string>")),
                "missing macOS document declaration for .{extension}"
            );
        }
    }
}
