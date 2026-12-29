use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::TextureId;
use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use kurbo::Affine;
use vello::{
    AaConfig, AaSupport, RenderParams, Renderer as VelloRenderer, RendererOptions as VelloOptions,
    Scene,
};
use wgpu::{TextureFormat, TextureUsages};
use winit::dpi::PhysicalSize;
use winit::window::Window;

#[cfg(windows)]
mod cpu;
#[cfg(any(windows, test))]
mod raster;
#[cfg(windows)]
pub(super) use cpu::{WindowRenderer, SharedRenderer};
#[cfg(not(windows))]
pub(super) type WindowRenderer = GpuState;
#[cfg(not(windows))]
pub(super) type SharedRenderer = SharedGpu;

use super::gpu_startup::{Backend, Stage, Startup};
use super::reader_cleanup::{Cleanup, ReaderCleanup};
use super::reader_layers::LayerRenderer;
use crate::app::DesktopApp;
use crate::reader::{ReaderFramePlan, ReaderPageTexture, ReaderScene};

struct PageTarget {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    texture_id: TextureId,
    size: [u32; 2],
    logical_size: egui::Vec2,
    content_left: f32,
    rendered_scene: Option<(u64, u64)>,
}

#[derive(Default)]
struct ReaderGpuResidency {
    images: HashMap<u64, usize>,
    uploaded_bytes: usize,
    current_image_bytes: usize,
    peak_scene_bytes: usize,
    current_scene_bytes: usize,
    rendered_at: Option<Instant>,
    trimmed_at: Option<Instant>,
    cleanup: ReaderCleanup,
}

impl ReaderGpuResidency {
    fn observe(&mut self, scene: &ReaderScene, now: Instant) {
        self.observe_rasters(
            &scene.images,
            crate::reader::render::scene_encoding_bytes(&scene.scene),
            now,
        );
    }

    fn observe_rasters(&mut self, images: &[peniko::ImageData], scene_bytes: usize, now: Instant) {
        let mut current = std::collections::HashSet::new();
        self.current_image_bytes = 0;
        for image in images {
            let id = image.data.id();
            if current.insert(id) {
                self.current_image_bytes += image.data.len();
            }
            if self.images.insert(id, image.data.len()).is_none() {
                self.uploaded_bytes += image.data.len();
            }
        }
        self.current_scene_bytes = scene_bytes;
        self.peak_scene_bytes = self.peak_scene_bytes.max(self.current_scene_bytes);
        self.rendered_at = Some(now);
    }

    fn has_unused_capacity(&self) -> bool {
        self.uploaded_bytes > (32 * 1024 * 1024).max(self.current_image_bytes.saturating_mul(4))
            || self.peak_scene_bytes
                > (2 * 1024 * 1024).max(self.current_scene_bytes.saturating_mul(4))
    }

    fn trim_delay(&self, now: Instant) -> Option<Duration> {
        if !self.has_unused_capacity() {
            return None;
        }
        let idle = self
            .rendered_at
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        let cooldown = self.trimmed_at.map_or(Duration::from_secs(20), |at| {
            now.saturating_duration_since(at)
        });
        Some(
            Duration::from_secs(2)
                .saturating_sub(idle)
                .max(Duration::from_secs(20).saturating_sub(cooldown)),
        )
    }
}

pub(crate) struct RendererReady {
    pub id: u64,
    pub result: Result<Box<VelloRenderer>, String>,
}

fn new_reader_renderer(device: &wgpu::Device) -> Result<VelloRenderer, String> {
    VelloRenderer::new(
        device,
        VelloOptions {
            antialiasing_support: AaSupport::area_only(),
            ..Default::default()
        },
    )
    .map_err(|error| error.to_string())
}

#[derive(Clone)]
pub(super) struct SharedGpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

pub(super) struct GpuState {
    shared: SharedGpu,
    startup: Option<Startup>,
    surface: Option<wgpu::Surface<'static>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    egui_renderer: Renderer,
    #[cfg(windows)]
    software_adapter: bool,
    vello_renderer: Option<VelloRenderer>,
    layer_renderer: Option<LayerRenderer>,
    prewarm_id: Option<u64>,
    page_target: Option<PageTarget>,
    retired_page_textures: Vec<TextureId>,
    clear_color: wgpu::Color,
    reader_residency: ReaderGpuResidency,
    memory_sample_at: Option<Instant>,
    sampled_frames: usize,
    sampled_ui_ms: f32,
    sampled_frame_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct WindowFrameState {
    size: PhysicalSize<u32>,
    scale_factor: f64,
    maximized: bool,
}

impl WindowFrameState {
    fn capture(window: &Window) -> Self {
        Self {
            size: window.inner_size(),
            scale_factor: window.scale_factor(),
            maximized: window.is_maximized(),
        }
    }
}

// GPU and CPU must evaluate input, including TSF edits and viewport commands,
// exactly once per frame. Only the final rasterization and presentation differ.
struct UiFrame {
    output: egui::FullOutput,
    plan: Option<ReaderFramePlan>,
    pixels_per_point: f32,
    ui_finished: Duration,
    fonts_finished: Duration,
    platform_finished: Duration,
}

#[allow(clippy::too_many_arguments)]
fn prepare_ui(
    window: &Window,
    app: &mut DesktopApp,
    egui_ctx: &egui::Context,
    egui_state: &mut egui_winit::State,
    previous_texture: Option<ReaderPageTexture>,
    max_texture_side: Option<usize>,
    frame_started: Instant,
    #[cfg(target_os = "linux")] frame_state: WindowFrameState,
    #[cfg(windows)] native_input: &mut Option<rebook_windows_text_input::TextInput>,
) -> UiFrame {
    let mut raw_input = egui_state.take_egui_input(window);
    raw_input.max_texture_side = max_texture_side;
    #[cfg(target_os = "windows")]
    if let Some(native) = native_input { native.begin_frame(egui_ctx, &mut raw_input); }
    let mut viewport_info = root_viewport_info(&raw_input);
    let mut plan = None;
    let mut output = egui_ctx.run_ui(raw_input, |ui| {
        #[cfg(target_os = "linux")]
        super::linux::begin_frame(ui.ctx(), frame_state.maximized, window.fullscreen().is_some());
        plan = app.ui(ui, previous_texture);
        #[cfg(target_os = "linux")]
        super::linux::resize_cursor(ui.ctx());
    });
    let ui_finished = frame_started.elapsed();
    crate::ui::resolve_interface_font_fallbacks(egui_ctx, &output.shapes);
    let fonts_finished = frame_started.elapsed();
    // ScaleFactorChanged is applied by begin_pass, so read this only after
    // run_ui instead of using the previous frame's scale.
    let pixels_per_point = egui_ctx.pixels_per_point();
    #[cfg(target_os = "windows")]
    if let Some(native) = native_input {
        if native.end_frame(egui_ctx, pixels_per_point) {
            output.platform_output.ime = None;
            // TextInput owns native IME enable/disable while TSF is active.
            // This changes only egui-winit's bookkeeping, so its None output
            // cannot disable IME or re-associate IMM during composition.
            egui_state.set_allow_ime(false);
        }
    }
    egui_state.handle_platform_output(window, std::mem::take(&mut output.platform_output));
    process_root_viewport_commands(window, egui_ctx, &mut viewport_info, &mut output);
    let platform_finished = frame_started.elapsed();

    UiFrame { output, plan, pixels_per_point, ui_finished, fonts_finished, platform_finished }
}

impl GpuState {
    #[cfg(not(windows))]
    pub(super) async fn new(window: Arc<Window>) -> Result<Self, String> {
        Self::start(window, Backend::configured()?).await
    }

    async fn start(window: Arc<Window>, backend: Backend) -> Result<Self, String> {
        let mut startup = Startup::new();
        let result = Self::initialize(window.clone(), backend, &mut startup).await;
        #[cfg(windows)]
        let result = match result {
            Err(error) if backend.can_retry_dx12(startup.tried_dx12) => {
                tracing::warn!(%error, "GPU initialization failed, retrying with DX12");
                Self::initialize(window, Backend::Dx12, &mut startup)
                    .await
                    .map_err(|retry| format!("{error}\nDX12 重试失败：{retry}"))
            }
            other => other,
        };
        #[cfg(windows)]
        let result = {
            let details = rebook_windows_window_background::graphics::take_diagnostics();
            for detail in &details {
                startup.log("gpu.driver", detail.clone());
            }
            result.map_err(|error| format!("{}\n{error}", details.join("\n")))
        };
        let mut gpu = result?;
        gpu.startup = Some(startup);
        Ok(gpu)
    }

    async fn initialize(
        window: Arc<Window>,
        backend: Backend,
        startup: &mut Startup,
    ) -> Result<Self, String> {
        let size = window.inner_size();
        startup.begin(backend);
        let instance = backend.instance();
        startup.record(Stage::Surface, String::new());
        let surface = instance
            .create_surface(window)
            .map_err(|error| error.to_string())?;
        let device_descriptor = wgpu::DeviceDescriptor {
            label: Some("rebook-device"),
            // Large default GPU heaps consume system RAM on integrated
            // GPUs even when the reader only needs a few small textures.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        };
        let (adapter, device, queue) = match startup
            .request(&instance, &surface, &device_descriptor, false)
            .await
        {
            Ok(gpu) => gpu,
            #[cfg(windows)]
            Err(primary) => {
                rebook_windows_window_background::graphics::inventory(&instance);
                return Err(primary);
            }
            #[cfg(not(windows))]
            Err(primary) => {
                tracing::warn!(%primary, "GPU initialization failed, trying software fallback");
                startup
                    .request(&instance, &surface, &device_descriptor, true)
                    .await
                    .map_err(|fallback| {
                        format!("GPU initialization failed (primary: {primary}; software fallback: {fallback})")
                    })?
            }
        };
        Self::configure(surface, size, SharedGpu { instance, adapter, device, queue }, startup)
    }

    pub(super) fn shared(&self) -> SharedGpu {
        self.shared.clone()
    }

    pub(super) fn for_reader(window: Arc<Window>, shared: SharedGpu) -> Result<Self, String> {
        let size = window.inner_size();
        let surface = shared.instance.create_surface(window).map_err(|e| e.to_string())?;
        if !shared.adapter.is_surface_supported(&surface) {
            return Err("Reader surface requires another adapter".into());
        }
        Self::configure(surface, size, shared, &mut Startup::new())
    }

    fn configure(
        surface: wgpu::Surface<'static>,
        size: winit::dpi::PhysicalSize<u32>,
        shared: SharedGpu,
        startup: &mut Startup,
    ) -> Result<Self, String> {
        let device = shared.device.clone();
        let queue = shared.queue.clone();
        let adapter = &shared.adapter;
        startup.record(Stage::Configure, String::new());
        let capabilities = surface.get_capabilities(adapter);
        let info = adapter.get_info();
        crate::diagnostics::log(
            "memory.gpu_device",
            &[
                crate::diagnostics::Field::Detail("adapter", &info.name),
                crate::diagnostics::Field::Detail("driver", &info.driver),
                crate::diagnostics::Field::Detail("backend", &format!("{:?}", info.backend)),
                crate::diagnostics::Field::Text("memory_hints", "MemoryUsage"),
            ],
        );
        if crate::smoke::enabled() {
            crate::smoke::stage(&format!("gpu: {:?}", adapter.get_info()));
            device.on_uncaptured_error(Arc::new(|error| {
                crate::smoke::gpu_error(format!("{error}"))
            }));
        }
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(TextureFormat::has_srgb_suffix)
            .or_else(|| capabilities.formats.first().copied())
            .ok_or_else(|| "当前 GPU 不支持窗口 Surface 格式".to_owned())?;
        let mut surface_config = surface
            .get_default_config(adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| "当前 GPU 不支持窗口 Surface".to_owned())?;
        surface_config.format = format;
        surface_config.usage = TextureUsages::RENDER_ATTACHMENT;
        surface_config.view_formats = super::egui_surface::view_formats(format);
        surface_config.desired_maximum_frame_latency = 1;
        // In a remote session the adapter can pass every capability check
        // yet DXGI may refuse to create a swap chain. Catch the actual error
        // here, before get_current_texture would panic on an unconfigured surface.
        #[cfg(windows)]
        let scopes = startup_error_scopes(&device);
        surface.configure(&device, &surface_config);
        #[cfg(windows)]
        check_startup_errors(scopes, "surface.configure")?;

        startup.record(Stage::Renderer, String::new());
        #[cfg(windows)]
        let scopes = startup_error_scopes(&device);
        let egui_renderer = Renderer::new(
            &device,
            super::egui_surface::paint_format(format),
            RendererOptions::default(),
        );
        // Compile this tiny compositor with the other startup pipelines, rather
        // than on the user's first scroll or first selection after opening.
        // d3d10warp.dll 10.0.26100.9711 can access-violate in the Vello
        // compute path even after successfully drawing the shelf. Only use
        // WARP for egui compositing and presentation when explicitly forced.
        let software_adapter = cfg!(windows) && info.device_type == wgpu::DeviceType::Cpu;
        let layer_renderer = (!software_adapter).then(|| LayerRenderer::new(&device));
        #[cfg(windows)]
        check_startup_errors(scopes, "renderer")?;
        Ok(Self {
            startup: None,
            shared,
            surface: Some(surface),
            device,
            queue,
            surface_config,
            egui_renderer,
            #[cfg(windows)]
            software_adapter,
            vello_renderer: None,
            layer_renderer,
            prewarm_id: None,
            page_target: None,
            retired_page_textures: Vec::new(),
            reader_residency: ReaderGpuResidency::default(),
            memory_sample_at: None,
            sampled_frames: 0,
            sampled_ui_ms: 0.0,
            sampled_frame_ms: 0.0,
            clear_color: wgpu::Color {
                r: 0.965,
                g: 0.957,
                b: 0.937,
                a: 1.0,
            },
        })
    }

    /// Called after presentation, so pipeline creation cannot delay the first
    /// reader-shell frame. Completion wakes the native event loop once.
    pub(super) fn prewarm_reader(
        &mut self,
        app: &DesktopApp,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        #[cfg(windows)]
        if self.software_adapter {
            return;
        }
        if !app.opening_drawn() || self.vello_renderer.is_some() || self.prewarm_id.is_some() {
            return;
        }
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.prewarm_id = Some(id);
        let device = self.device.clone();
        let proxy = proxy.clone();
        runtime.spawn_blocking(move || {
            let started = Instant::now();
            let result = new_reader_renderer(&device).map(Box::new);
            crate::diagnostics::log(
                "render.reader_prewarm",
                &[
                    crate::diagnostics::Field::F32(
                        "renderer_init_ms",
                        started.elapsed().as_secs_f32() * 1000.0,
                    ),
                    crate::diagnostics::Field::Bool("success", result.is_ok()),
                ],
            );
            let _ = proxy.send_event(super::UserEvent::ReaderRendererReady(RendererReady {
                id,
                result,
            }));
        });
    }

    pub(super) fn complete_prewarm(
        &mut self,
        message: RendererReady,
        expected: bool,
        runtime: &tokio::runtime::Runtime,
    ) {
        if self.prewarm_id != Some(message.id) {
            runtime.spawn_blocking(move || drop(message));
            return;
        }
        self.prewarm_id = None;
        match message.result {
            Ok(renderer) if expected && self.vello_renderer.is_none() => {
                self.vello_renderer = Some(*renderer);
            }
            Ok(renderer) => {
                runtime.spawn_blocking(move || drop(renderer));
            }
            Err(error) => tracing::warn!(%error, "reader renderer prewarm failed"),
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn detach_surface(&mut self) {
        self.surface = None;
    }

    #[cfg(target_os = "linux")]
    pub(super) fn attach_surface(&mut self, window: Arc<Window>) -> Result<(), String> {
        let size = window.inner_size();
        let surface = self.shared.instance.create_surface(window).map_err(|e| e.to_string())?;
        if !surface.get_capabilities(&self.shared.adapter).formats.contains(&self.surface_config.format) {
            return Err("Restored shelf surface is incompatible with the current adapter".into());
        }
        self.surface_config.width = size.width.max(1);
        self.surface_config.height = size.height.max(1);
        surface.configure(&self.device, &self.surface_config);
        self.surface = Some(surface);
        Ok(())
    }

    fn configure_surface(&self) {
        if let Some(surface) = &self.surface {
            surface.configure(&self.device, &self.surface_config);
        }
    }

    pub(super) fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0
            || size.height == 0
            || (self.surface_config.width == size.width
                && self.surface_config.height == size.height)
        {
            return;
        }
        self.surface_config.width = size.width;
        self.surface_config.height = size.height;
        self.configure_surface();
    }

    pub(super) fn set_clear_color(&mut self, color: wgpu::Color) {
        self.clear_color = color;
    }

    fn acquire_surface_frame(
        &mut self,
        window: &Window,
    ) -> Result<Option<wgpu::SurfaceTexture>, String> {
        let Some(surface) = &self.surface else { return Ok(None) };
        let mut recovery_attempted = false;
        loop {
            // Viewport commands can minimize the window in the middle of this
            // frame, before Windows delivers its zero-sized Resized event.
            if !window_can_render(window) {
                return Ok(None);
            }
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame) => return Ok(Some(frame)),
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) if !recovery_attempted => {
                    crate::diagnostics::log(
                        "render.surface",
                        &[crate::diagnostics::Field::Text(
                            "status",
                            "suboptimal_recovering",
                        )],
                    );
                    // A suboptimal frame can still target the old DXGI swapchain
                    // extent after Windows has already resized the client area.
                    // Merely requesting another redraw is insufficient because
                    // `resize` sees the desired dimensions in `surface_config`
                    // and skips an otherwise-identical configure call forever.
                    drop(frame);
                    self.configure_surface();
                    recovery_attempted = true;
                }
                wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                    crate::diagnostics::log(
                        "render.surface",
                        &[crate::diagnostics::Field::Text(
                            "status",
                            "suboptimal_deferred",
                        )],
                    );
                    window.request_redraw();
                    return Ok(Some(frame));
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost
                    if !recovery_attempted =>
                {
                    crate::diagnostics::log(
                        "render.surface",
                        &[crate::diagnostics::Field::Text(
                            "status",
                            "lost_or_outdated_recovering",
                        )],
                    );
                    // A fullscreen/IME compositor transition can invalidate the
                    // swapchain between redraw events. Recover and acquire again
                    // now so the current redraw still presents a complete frame.
                    self.configure_surface();
                    recovery_attempted = true;
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    crate::diagnostics::log(
                        "render.surface",
                        &[crate::diagnostics::Field::Text(
                            "status",
                            "lost_or_outdated_deferred",
                        )],
                    );
                    window.request_redraw();
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    crate::diagnostics::log(
                        "render.surface",
                        &[crate::diagnostics::Field::Text(
                            "status",
                            "timeout_or_occluded",
                        )],
                    );
                    return Ok(None);
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    return Err("Surface validation failed".into());
                }
            }
        }
    }

    pub(super) fn render(
        &mut self,
        window: &Window,
        app: &mut DesktopApp,
        egui_ctx: &egui::Context,
        egui_state: &mut egui_winit::State,
        #[cfg(target_os = "windows")] native_input: &mut Option<rebook_windows_text_input::TextInput>,
    ) -> Result<(), String> {
        let frame_started = std::time::Instant::now();
        if !window_can_render(window) {
            return Ok(());
        }
        // Fullscreen transitions can deliver a redraw before their Resized event.
        // Always configure from the window's current client size before acquiring.
        let frame_state = WindowFrameState::capture(window);
        self.resize(frame_state.size);

        let previous_texture = self.page_texture();
        let UiFrame {
            mut output, plan, pixels_per_point, ui_finished, fonts_finished, platform_finished,
        } = prepare_ui(
            window, app, egui_ctx, egui_state, previous_texture,
            usize::try_from(self.device.limits().max_texture_dimension_2d).ok(),
            frame_started,
            #[cfg(target_os = "linux")] frame_state,
            #[cfg(windows)] native_input,
        );

        // Maximize/restore commands run after egui has laid out this frame.
        // Windows may already have moved the HWND to its new bounds while the
        // swapchain and these shapes still have the previous size. Submitting
        // that frame exposes an old-sized window image at the new origin.
        if frame_state != WindowFrameState::capture(window) {
            self.update_egui_textures(&mut output.textures_delta);
            self.free_egui_textures(&mut output.textures_delta);
            window.request_redraw();
            return Ok(());
        }

        let mut page_target_recreated = false;
        if let Some(plan) = plan {
            if self
                .page_target
                .as_ref()
                .and_then(|target| target.rendered_scene)
                .is_some_and(|(id, _)| id != plan.scene_id)
            {
                self.vello_renderer = None;
                self.reader_residency = ReaderGpuResidency::default();
                if let Some(layers) = &mut self.layer_renderer {
                    layers.clear();
                }
                if let Some(target) = &mut self.page_target {
                    target.rendered_scene = None;
                }
            }
            let hold = hold_reader_texture(
                self.page_target
                    .as_ref()
                    .and_then(|target| target.rendered_scene),
                plan,
            );
            let recreated = !hold && self.ensure_page_target(plan, pixels_per_point);
            page_target_recreated = recreated;
            let (pressed, scrolled) = egui_ctx.input(|i| {
                (
                    i.pointer.any_down(),
                    i.smooth_scroll_delta != egui::Vec2::ZERO,
                )
            });
            let busy = pressed
                || app.reader_animating()
                || plan.reflow_pending
                || self.prewarm_id.is_some();
            let trim = !busy
                && !scrolled
                && !self
                    .layer_renderer
                    .as_ref()
                    .is_some_and(LayerRenderer::pending)
                && self
                    .reader_residency
                    .trim_delay(Instant::now())
                    .is_some_and(|delay| delay.is_zero());
            if trim {
                // wgpu retains submitted resources until the GPU is done with
                // them. The page target remains intact while Vello recreates its
                // atlas and work-buffer pool, then replays this same scene.
                self.vello_renderer = None;
                crate::diagnostics::log(
                    "memory.gpu_trim",
                    &[
                        crate::diagnostics::Field::Usize(
                            "uploaded_image_bytes",
                            self.reader_residency.uploaded_bytes,
                        ),
                        crate::diagnostics::Field::Usize(
                            "active_image_bytes",
                            self.reader_residency.current_image_bytes,
                        ),
                    ],
                );
                self.reader_residency = ReaderGpuResidency {
                    trimmed_at: Some(Instant::now()),
                    ..Default::default()
                };
            }
            let needs_render = recreated
                || trim
                || (window.has_focus()
                    && self
                        .layer_renderer
                        .as_ref()
                        .is_some_and(LayerRenderer::pending))
                || self
                    .page_target
                    .as_ref()
                    .is_some_and(|target| reader_scene_needs_render(target.rendered_scene, plan));
            let mut rendered = false;
            if needs_render && !hold && self.prewarm_id.is_none() {
                let capture_timings = self
                    .page_target
                    .as_ref()
                    .is_some_and(|target| target.rendered_scene.is_none());
                let encoding_started = Instant::now();
                #[cfg(windows)]
                if self.software_adapter {
                    self.upload_software_page(app, plan, pixels_per_point)?;
                    rendered = true;
                }
                if !rendered {
                    rendered = self.render_reader_layers(app, plan, pixels_per_point)?;
                }
                if !rendered && let Some(scene) = app.reader_scene(pixels_per_point) {
                    let encoding_ms = encoding_started.elapsed().as_secs_f32() * 1000.0;
                    if cfg!(debug_assertions) && capture_timings {
                        crate::diagnostics::log(
                            "render.reader_scene_encoding",
                            &[crate::diagnostics::Field::F32(
                                "scene_encoding_ms",
                                encoding_ms,
                            )],
                        );
                    }
                    self.render_reader_scene(&scene, plan, pixels_per_point)?;
                    self.reader_residency.observe(&scene, Instant::now());
                    rendered = true;
                }
            }
            let pending = self
                .layer_renderer
                .as_ref()
                .is_some_and(LayerRenderer::pending);
            self.reader_residency.cleanup.frame(
                Instant::now(),
                rendered,
                busy || pending,
                scrolled,
            );
            if window.has_focus() && pending {
                egui_ctx.request_repaint_after(Duration::from_millis(16));
            }
            if !busy
                && !pending
                && let Some(delay) = self.reader_residency.trim_delay(Instant::now())
            {
                egui_ctx.request_repaint_after(delay.max(Duration::from_millis(1)));
            }
        } else {
            // No reader is displayed. Retire its texture after this frame and
            // release Vello's work-buffer pool; reopen lazily on the next book.
            if let Some(target) = self.page_target.take() {
                self.retired_page_textures.push(target.texture_id);
            }
            // Release the previous book's atlas once, while retaining the fresh
            // empty renderer prepared for this open across header/TOC frames.
            if !app.opening_visible()
                || !self.reader_residency.images.is_empty()
                || self.reader_residency.rendered_at.is_some()
            {
                self.vello_renderer = None;
            }
            self.reader_residency = ReaderGpuResidency::default();
            if let Some(layers) = &mut self.layer_renderer {
                layers.clear();
            }
        }
        // UI state is evaluated once. Substitute only the body image after its
        // new pixels are ready, keeping chrome, scroll anchors and the body in
        // the same presentation instead of showing a one-frame-old texture.
        let mut body_submitted = false;
        if let Some(plan) = plan
            && let Some(target) = &mut self.page_target
            && (!reader_scene_needs_render(target.rendered_scene, plan)
                || hold_reader_texture(target.rendered_scene, plan))
        {
            if !hold_reader_texture(target.rendered_scene, plan) {
                target.content_left = plan.content_left;
            }
            if let Some(previous) = previous_texture {
                let texture = ReaderPageTexture {
                    id: target.texture_id,
                    size: target.logical_size,
                    content_left: target.content_left,
                };
                body_submitted =
                    replace_reader_texture(&mut output.shapes, previous.id, texture, plan);
            }
        }
        if page_target_recreated && !body_submitted {
            // The first body has no image placeholder in the opening shell.
            window.request_redraw();
        }

        let reader_finished = frame_started.elapsed();
        let paint_jobs = egui_ctx.tessellate(output.shapes, pixels_per_point);
        let tessellation_finished = frame_started.elapsed();
        let screen = ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point,
        };
        self.update_egui_textures(&mut output.textures_delta);

        let textures_finished = frame_started.elapsed();
        let Some(frame) = self.acquire_surface_frame(window)? else {
            self.free_egui_textures(&mut output.textures_delta);
            return Ok(());
        };
        let acquisition_finished = frame_started.elapsed();
        let extent = frame.texture.size();
        let current_state = WindowFrameState::capture(window);
        if frame_state != current_state
            || extent.width != frame_state.size.width
            || extent.height != frame_state.size.height
        {
            drop(frame);
            if current_state.size != frame_state.size {
                self.resize(current_state.size);
            } else if extent.width != frame_state.size.width
                || extent.height != frame_state.size.height
            {
                self.configure_surface();
            }
            self.free_egui_textures(&mut output.textures_delta);
            window.request_redraw();
            return Ok(());
        }
        // Resize presents one complete UI at the current window size. Reusing
        // the body texture avoids an extra full-window screenshot/copy/present.
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor {
                format: Some(super::egui_surface::paint_format(self.surface_config.format)),
                ..Default::default()
            });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("egui-encoder"),
            });
        let callback_commands = self.egui_renderer.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            &paint_jobs,
            &screen,
        );
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.egui_renderer
                .render(&mut pass.forget_lifetime(), &paint_jobs, &screen);
        }
        let encoding_finished = frame_started.elapsed();
        self.queue
            .submit(callback_commands.into_iter().chain([encoder.finish()]));
        let submission_finished = frame_started.elapsed();
        // X11 can change the native extent while the GPU submission is in flight,
        // before winit delivers Resized. Never present the previous-sized image.
        let present_size = window.inner_size();
        #[cfg(target_os = "linux")]
        if present_size != frame_state.size {
            drop(view);
            drop(frame);
            self.free_egui_textures(&mut output.textures_delta);
            window.request_redraw();
            return Ok(());
        }
        window.pre_present_notify();
        crate::smoke::validate_presentation(
            [present_size.width, present_size.height],
            screen.size_in_pixels,
            [extent.width, extent.height],
        )?;
        self.queue.present(frame);
        if let Some(startup) = self.startup.take() {
            startup.record(Stage::FirstPresent, String::new());
        }
        #[cfg(all(target_os = "macos", not(feature = "mac-app-store")))]
        crate::updater::macos::frame_presented();
        #[cfg(target_os = "windows")]
        crate::updater::portable::frame_presented();
        let presentation_finished = frame_started.elapsed();
        let reader_ready = body_submitted;
        app.record_open_presentation(reader_ready, egui_ctx);
        if presentation_finished.as_millis() >= 100 {
            use crate::diagnostics::{Field, log};
            let ms = |duration: std::time::Duration| duration.as_secs_f32() * 1000.0;
            log(
                "render.frame_slow",
                &[
                    Field::F32("total_ms", ms(presentation_finished)),
                    Field::F32("ui_ms", ms(ui_finished)),
                    Field::F32("fonts_ms", ms(fonts_finished - ui_finished)),
                    Field::F32("platform_ms", ms(platform_finished - fonts_finished)),
                    Field::F32("reader_ms", ms(reader_finished - platform_finished)),
                    Field::F32(
                        "tessellation_ms",
                        ms(tessellation_finished - reader_finished),
                    ),
                    Field::F32("textures_ms", ms(textures_finished - tessellation_finished)),
                    Field::F32("acquire_ms", ms(acquisition_finished - textures_finished)),
                    Field::F32("encode_ms", ms(encoding_finished - acquisition_finished)),
                    Field::F32("submit_ms", ms(submission_finished - encoding_finished)),
                    Field::F32(
                        "present_ms",
                        ms(presentation_finished - submission_finished),
                    ),
                    Field::Bool("reader", plan.is_some()),
                    Field::Bool("recreated", page_target_recreated),
                ],
            );
        }
        if crate::smoke::enabled() {
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(std::time::Duration::from_secs(10)),
                })
                .map_err(|error| error.to_string())?;
            if app.reader_expected() == crate::smoke::expects_book() || app.startup_error().is_some() {
                crate::smoke::presented(reader_ready, app.startup_error())?;
            }
        }
        self.free_egui_textures(&mut output.textures_delta);
        // Process completed submissions and dropped resource handles without
        // blocking the UI. Shelf frames may otherwise become idle immediately.
        self.device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| error.to_string())?;
        self.sampled_frames += 1;
        self.sampled_ui_ms += ui_finished.as_secs_f32() * 1000.0;
        self.sampled_frame_ms += presentation_finished.as_secs_f32() * 1000.0;
        self.sample_gpu_memory(egui_ctx);
        Ok(())
    }

    fn sample_gpu_memory(&mut self, egui_ctx: &egui::Context) {
        if self
            .memory_sample_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(10))
        {
            return;
        }
        let elapsed = self
            .memory_sample_at
            .map_or(0.0, |at| at.elapsed().as_secs_f32());
        self.memory_sample_at = Some(Instant::now());
        let frames = std::mem::take(&mut self.sampled_frames);
        let ui_ms = std::mem::take(&mut self.sampled_ui_ms);
        let frame_ms = std::mem::take(&mut self.sampled_frame_ms);
        let causes = format!("{:?}", egui_ctx.repaint_causes());
        crate::diagnostics::log(
            "render.activity",
            &[
                crate::diagnostics::Field::Usize("frames", frames),
                crate::diagnostics::Field::F32("sample_seconds", elapsed),
                crate::diagnostics::Field::F32("ui_ms", ui_ms),
                crate::diagnostics::Field::F32("frame_ms", frame_ms),
                crate::diagnostics::Field::Detail("repaint_causes", &causes),
            ],
        );
        let page_bytes = self.page_target.as_ref().map_or(0, |target| {
            target.size[0] as usize * target.size[1] as usize * 4
        });
        let retained_bytes = 0;
        let allocator = self.device.generate_allocator_report();
        let vello_buffers = allocator.as_ref().map_or(0, |report| {
            report
                .allocations
                .iter()
                .filter(|allocation| allocation.name.starts_with("vello."))
                .map(|allocation| allocation.size)
                .sum::<u64>()
        });
        crate::diagnostics::log(
            "memory.gpu",
            &[
                crate::diagnostics::Field::Usize("page_target_bytes", page_bytes),
                crate::diagnostics::Field::Usize(
                    "tile_cache_bytes",
                    self.layer_renderer
                        .as_ref()
                        .map_or(0, LayerRenderer::cache_bytes),
                ),
                crate::diagnostics::Field::Usize(
                    "layer_atlas_bytes",
                    self.layer_renderer
                        .as_ref()
                        .map_or(0, LayerRenderer::atlas_bytes),
                ),
                crate::diagnostics::Field::Usize("retained_frame_bytes", retained_bytes),
                crate::diagnostics::Field::U64("vello_buffer_bytes", vello_buffers),
                crate::diagnostics::Field::Usize(
                    "surface_width",
                    self.surface_config.width as usize,
                ),
                crate::diagnostics::Field::Usize(
                    "surface_height",
                    self.surface_config.height as usize,
                ),
                crate::diagnostics::Field::Bool("allocator_report_available", allocator.is_some()),
                crate::diagnostics::Field::U64(
                    "allocator_allocated_bytes",
                    allocator
                        .as_ref()
                        .map_or(0, |report| report.total_allocated_bytes),
                ),
                crate::diagnostics::Field::U64(
                    "allocator_reserved_bytes",
                    allocator
                        .as_ref()
                        .map_or(0, |report| report.total_reserved_bytes),
                ),
                // Vello does not expose its atlas capacity. Upload history is an
                // indicator for reclamation, not a measurement of driver memory.
                crate::diagnostics::Field::Usize(
                    "uploaded_image_bytes",
                    self.reader_residency.uploaded_bytes,
                ),
                crate::diagnostics::Field::Usize(
                    "active_image_bytes",
                    self.reader_residency.current_image_bytes,
                ),
                crate::diagnostics::Field::Usize(
                    "peak_scene_encoding_bytes",
                    self.reader_residency.peak_scene_bytes,
                ),
            ],
        );
    }

    fn update_egui_textures(&mut self, textures_delta: &mut egui::TexturesDelta) {
        for (id, image_deltas) in textures_delta.set.drain() {
            for image_delta in image_deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, id, &image_delta);
            }
        }
    }

    pub(super) fn reader_visibility(&mut self, hidden: bool) {
        if self.page_target.is_some() {
            self.reader_residency
                .cleanup
                .set_hidden(Instant::now(), hidden);
        }
    }

    pub(super) fn cleanup_deadline(&self) -> Option<Instant> {
        self.reader_residency.cleanup.deadline()
    }

    pub(super) fn cleanup_if_due(&mut self) {
        if let Some(action) = self.reader_residency.cleanup.take_due(Instant::now()) {
            self.cleanup_reader(action);
        }
    }

    pub(super) fn reader_memory_warning(&mut self) {
        let action = self.reader_residency.cleanup.pressure(Instant::now());
        self.cleanup_reader(action);
    }

    fn cleanup_reader(&mut self, action: Cleanup) {
        let buffers = self
            .vello_renderer
            .as_mut()
            .map_or(0, |renderer| match action {
                Cleanup::Trim => renderer.trim_buffer_pool(),
                Cleanup::Clear | Cleanup::ClearAndEvictOffscreen | Cleanup::ClearHiddenLayers => {
                    renderer.clear_buffer_pool()
                }
            });
        let tiles = self.layer_renderer.as_mut().map_or(0, |layers| match action {
            Cleanup::ClearHiddenLayers => {
                // Keep the composited page and both renderers for instant restore.
                let released = layers.cache_bytes() + layers.atlas_bytes();
                layers.clear();
                released
            }
            Cleanup::ClearAndEvictOffscreen => layers.release_offscreen(),
            _ => 0,
        });
        if buffers != 0 || tiles != 0 {
            // No redraw or blocking wait. The current page stays compositable.
            let _ = self.device.poll(wgpu::PollType::Poll);
            crate::diagnostics::log(
                "memory.reader_cleanup",
                &[
                    crate::diagnostics::Field::U64("buffer_bytes", buffers),
                    crate::diagnostics::Field::Usize("tile_bytes", tiles),
                ],
            );
        }
    }

    pub(super) fn release_offscreen_covers(&mut self, app: &mut DesktopApp, ctx: &egui::Context) {
        // A minimized window won't drain egui's pending frees. free_texture
        // removes by ID and tolerates the same free on the next painted frame.
        let ids = app.release_offscreen_covers(ctx);
        for id in &ids {
            self.egui_renderer.free_texture(id);
        }
        if !ids.is_empty() {
            crate::diagnostics::log(
                "covers.released",
                &[crate::diagnostics::Field::Usize("textures", ids.len())],
            );
        }
    }

    fn free_egui_textures(&mut self, textures_delta: &mut egui::TexturesDelta) {
        for id in self.retired_page_textures.drain(..) {
            self.egui_renderer.free_texture(&id);
        }
        for id in textures_delta.free.drain() {
            self.egui_renderer.free_texture(&id);
        }
    }

    fn page_texture(&self) -> Option<ReaderPageTexture> {
        self.page_target.as_ref().map(|target| ReaderPageTexture {
            id: target.texture_id,
            size: target.logical_size,
            content_left: target.content_left,
        })
    }

    fn page_texture_usage(&self) -> TextureUsages {
        #[cfg(windows)]
        if self.software_adapter {
            return TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING;
        }
        TextureUsages::STORAGE_BINDING | TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT
    }

    fn ensure_page_target(&mut self, plan: ReaderFramePlan, pixels_per_point: f32) -> bool {
        let size = [
            physical_dimension(plan.rect.width(), pixels_per_point),
            physical_dimension(plan.rect.height(), pixels_per_point),
        ];
        if self
            .page_target
            .as_ref()
            .is_some_and(|target| target.size == size)
        {
            return false;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            texture_binding_view_dimension: None,
            label: Some("reader-vello-target"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: self.page_texture_usage(),
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // Register a new native texture instead of rebinding the texture ID used by
        // the egui shapes already built for this frame. The previous ID stays alive
        // until those shapes have been submitted, so rapid panel motion can never
        // sample a half-swapped Vello target.
        let texture_id = self.egui_renderer.register_native_texture(
            &self.device,
            &view,
            wgpu::FilterMode::Linear,
        );
        let previous = self.page_target.replace(PageTarget {
            _texture: texture,
            view,
            texture_id,
            size,
            logical_size: plan.rect.size(),
            content_left: plan.content_left,
            rendered_scene: None,
        });
        if let Some(previous) = previous {
            self.retired_page_textures.push(previous.texture_id);
        }
        true
    }

    #[cfg(windows)]
    fn upload_software_page(&mut self, app: &mut DesktopApp, plan: ReaderFramePlan, scale: f32) -> Result<(), String> {
        let target = self.page_target.as_mut().ok_or("Missing page target")?;
        let [width, height] = target.size;
        let image = cpu::page_image(app, plan, scale, target.size, None)?;
        self.queue.write_texture(
            target._texture.as_image_copy(),
            bytemuck::cast_slice(&image.pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            target._texture.size(),
        );
        target.rendered_scene = Some((plan.scene_id, plan.scene_revision));
        Ok(())
    }

    fn render_reader_layers(
        &mut self,
        app: &mut DesktopApp,
        plan: ReaderFramePlan,
        scale: f32,
    ) -> Result<bool, String> {
        let Some(scene) = app.reader_layers() else {
            if let Some(layers) = &mut self.layer_renderer {
                layers.clear();
            }
            return Ok(false);
        };
        if self.vello_renderer.is_none() {
            self.vello_renderer = Some(new_reader_renderer(&self.device)?);
        }
        if self.layer_renderer.is_none() {
            self.layer_renderer = Some(LayerRenderer::new(&self.device));
        }
        let Some(target) = self.page_target.as_mut() else {
            return Ok(false);
        };
        let stats = self.layer_renderer.as_mut().unwrap().render(
            &self.device,
            &self.queue,
            self.vello_renderer.as_mut().unwrap(),
            &target.view,
            target.size,
            plan,
            scale,
            &scene,
        )?;
        let Some(stats) = stats else {
            return Ok(false);
        };
        self.reader_residency
            .observe_rasters(&stats.images, stats.scene_bytes, Instant::now());
        target.rendered_scene = Some((plan.scene_id, plan.scene_revision));
        if cfg!(debug_assertions) && (stats.tiles > 0 || stats.submit_ms >= 16.0) {
            use crate::diagnostics::{Field, log};
            log(
                "render.reader_layers",
                &[
                    Field::Usize("cache_hits", stats.hits),
                    Field::Usize("new_tiles", stats.tiles),
                    Field::Usize("rasterized_pixels", stats.rasterized_pixels),
                    Field::Usize("uploaded_image_bytes", stats.image_bytes),
                    Field::Usize(
                        "tile_cache_bytes",
                        self.layer_renderer.as_ref().unwrap().cache_bytes(),
                    ),
                    Field::F32("submit_ms", stats.submit_ms),
                    Field::Bool("pending", stats.pending),
                ],
            );
        }
        Ok(true)
    }

    fn render_reader_scene(
        &mut self,
        scene: &ReaderScene,
        plan: ReaderFramePlan,
        pixels_per_point: f32,
    ) -> Result<(), String> {
        let capture_timings = self
            .page_target
            .as_ref()
            .is_some_and(|target| target.rendered_scene.is_none());
        let started = std::time::Instant::now();
        if self.vello_renderer.is_none() {
            self.vello_renderer = Some(new_reader_renderer(&self.device)?);
        }
        let init_finished = started.elapsed();
        let renderer = self.vello_renderer.as_mut().unwrap();
        let Some(target) = self.page_target.as_mut() else {
            return Ok(());
        };
        let mut physical_scene = Scene::new();
        physical_scene.append(
            &scene.scene,
            Some(Affine::scale(f64::from(pixels_per_point))),
        );
        let append_finished = started.elapsed();
        renderer
            .render_to_texture(
                &self.device,
                &self.queue,
                &physical_scene,
                &target.view,
                &RenderParams {
                    base_color: plan.background,
                    width: target.size[0],
                    height: target.size[1],
                    antialiasing_method: AaConfig::Area,
                },
            )
            .map_err(|error| error.to_string())?;
        let submit_finished = started.elapsed();
        target.rendered_scene = Some((plan.scene_id, plan.scene_revision));
        if cfg!(debug_assertions) && capture_timings {
            use crate::diagnostics::{Field, log};
            let ms = |duration: Duration| duration.as_secs_f32() * 1000.0;
            log(
                "render.reader_breakdown",
                &[
                    Field::F32("renderer_init_ms", ms(init_finished)),
                    Field::F32("scene_append_ms", ms(append_finished - init_finished)),
                    Field::F32("render_submit_ms", ms(submit_finished - append_finished)),
                ],
            );
        }
        if started.elapsed().as_millis() >= 16 {
            crate::diagnostics::log(
                "render.reader_scene_slow",
                &[
                    crate::diagnostics::Field::F32(
                        "elapsed_ms",
                        started.elapsed().as_secs_f32() * 1000.0,
                    ),
                    crate::diagnostics::Field::Usize("images", scene.images.len()),
                ],
            );
        }
        Ok(())
    }
}

#[cfg(windows)]
fn startup_error_scopes(device: &wgpu::Device) -> [wgpu::ErrorScopeGuard; 3] {
    use wgpu::ErrorFilter::*;
    [Internal, OutOfMemory, Validation].map(|filter| device.push_error_scope(filter))
}

#[cfg(windows)]
fn check_startup_errors(scopes: [wgpu::ErrorScopeGuard; 3], stage: &str) -> Result<(), String> {
    let mut error = None;
    for scope in scopes.into_iter().rev() {
        if let Some(err) = pollster::block_on(scope.pop()) {
            error = Some(format!("{stage}: {err}"));
        }
    }
    error.map_or(Ok(()), Err)
}

fn root_viewport_info(input: &egui::RawInput) -> egui::ViewportInfo {
    input
        .viewports
        .get(&egui::ViewportId::ROOT)
        .cloned()
        .unwrap_or_default()
}

fn process_root_viewport_commands(
    window: &Window,
    egui_ctx: &egui::Context,
    viewport_info: &mut egui::ViewportInfo,
    output: &mut egui::FullOutput,
) {
    let Some(root_output) = output.viewport_output.get_mut(&egui::ViewportId::ROOT) else {
        return;
    };
    let mut actions_requested = Vec::new();
    for command in &root_output.commands {
        if let egui::ViewportCommand::Minimized(minimized) = command {
            crate::diagnostics::log(
                "window.minimize",
                &[crate::diagnostics::Field::Bool("requested", *minimized)],
            );
        }
    }
    egui_winit::process_viewport_commands(
        egui_ctx,
        viewport_info,
        root_output.commands.drain(..),
        window,
        &mut actions_requested,
    );
    if !actions_requested.is_empty() {
        crate::diagnostics::log(
            "viewport.actions.unsupported",
            &[crate::diagnostics::Field::Usize(
                "count",
                actions_requested.len(),
            )],
        );
    }
}

pub(super) fn window_can_render(window: &Window) -> bool {
    let size = window.inner_size();
    size.width > 0 && size.height > 0 && window.is_minimized() != Some(true)
}

fn reader_scene_needs_render(rendered_scene: Option<(u64, u64)>, plan: ReaderFramePlan) -> bool {
    rendered_scene != Some((plan.scene_id, plan.scene_revision))
}

fn hold_reader_texture(rendered_scene: Option<(u64, u64)>, plan: ReaderFramePlan) -> bool {
    plan.reflow_pending
        && !plan.live_resize_preview
        && rendered_scene.is_some_and(|(id, _)| id == plan.scene_id)
}

/// Replace just the reader image in already evaluated UI output. Its clip and
/// z-order stay intact; updating the native binding early would stretch the old
/// rectangle, and rerunning UI could process input or scroll restoration twice.
fn replace_reader_texture(
    shapes: &mut [egui::epaint::ClippedShape],
    previous: TextureId,
    texture: ReaderPageTexture,
    plan: ReaderFramePlan,
) -> bool {
    fn replace(
        shape: &mut egui::Shape,
        previous: TextureId,
        texture: ReaderPageTexture,
        rect: egui::Rect,
    ) -> bool {
        match shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id == previous => {
                let bounds = mesh.calc_bounds();
                if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
                    return false;
                }
                let mesh = Arc::make_mut(mesh);
                mesh.texture_id = texture.id;
                for vertex in &mut mesh.vertices {
                    vertex.pos = egui::pos2(
                        rect.left()
                            + (vertex.pos.x - bounds.left()) / bounds.width() * rect.width(),
                        rect.top()
                            + (vertex.pos.y - bounds.top()) / bounds.height() * rect.height(),
                    );
                }
                true
            }
            egui::Shape::Rect(image) => {
                let Some(brush) = image
                    .brush
                    .as_mut()
                    .filter(|brush| brush.fill_texture_id == previous)
                else {
                    return false;
                };
                Arc::make_mut(brush).fill_texture_id = texture.id;
                image.rect = rect;
                true
            }
            egui::Shape::Vec(children) => children.iter_mut().fold(false, |found, child| {
                replace(child, previous, texture, rect) || found
            }),
            _ => false,
        }
    }
    let rect = texture.destination(plan.rect, plan.preview_left);
    shapes.iter_mut().fold(false, |found, shape| {
        replace(&mut shape.shape, previous, texture, rect) || found
    })
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn physical_dimension(points: f32, pixels_per_point: f32) -> u32 {
    let pixels = (points * pixels_per_point).ceil();
    if !pixels.is_finite() || pixels <= 1.0 {
        return 1;
    }
    pixels.min(u32::MAX as f32) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_trim_waits_for_idle_and_observes_cooldown() {
        let now = Instant::now();
        let mut residency = ReaderGpuResidency {
            uploaded_bytes: 64 * 1024 * 1024,
            current_image_bytes: 1024,
            rendered_at: Some(now),
            ..Default::default()
        };
        assert_eq!(residency.trim_delay(now), Some(Duration::from_secs(2)));
        assert_eq!(
            residency.trim_delay(now + Duration::from_secs(2)),
            Some(Duration::ZERO)
        );
        residency.trimmed_at = Some(now);
        assert_eq!(
            residency.trim_delay(now + Duration::from_secs(2)),
            Some(Duration::from_secs(18))
        );
        residency.current_image_bytes = residency.uploaded_bytes;
        assert_eq!(residency.trim_delay(now + Duration::from_secs(30)), None);
    }

    fn plan(scene_id: u64, scene_revision: u64) -> ReaderFramePlan {
        ReaderFramePlan {
            rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(100.0)),
            scene_id,
            scene_revision,
            background: peniko::Color::BLACK,
            content_left: 0.0,
            preview_left: 0.0,
            reflow_pending: false,
            live_resize_preview: false,
        }
    }

    #[test]
    fn a_new_reader_renders_even_when_its_revision_matches_the_previous_reader() {
        assert!(reader_scene_needs_render(Some((7, 1)), plan(8, 1)));
        assert!(!reader_scene_needs_render(Some((8, 1)), plan(8, 1)));
        assert!(reader_scene_needs_render(Some((8, 1)), plan(8, 2)));
    }
}

#[cfg(test)]
mod resize_presentation_tests {
    use super::*;
    #[test]
    fn new_body_replaces_old_image_in_the_same_frame_without_changing_chrome() {
        let previous = TextureId::User(1);
        let texture = ReaderPageTexture {
            id: TextureId::User(2),
            size: egui::vec2(1400.0, 700.0),
            content_left: 300.0,
        };
        let plan = ReaderFramePlan {
            rect: egui::Rect::from_min_size(egui::pos2(256.0, 48.0), texture.size),
            scene_id: 3,
            scene_revision: 4,
            background: peniko::Color::WHITE,
            content_left: 300.0,
            preview_left: 300.0,
            reflow_pending: false,
            live_resize_preview: false,
        };
        let chrome = egui::Shape::rect_filled(
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(256.0, 700.0)),
            0.0,
            egui::Color32::WHITE,
        );
        let mut shapes = vec![
            egui::epaint::ClippedShape {
                transform_after_tessellation: egui::emath::TSTransform::IDENTITY,
                clip_rect: plan.rect,
                shape: egui::Shape::image(
                    previous,
                    egui::Rect::from_min_size(plan.rect.min, egui::vec2(800.0, 500.0)),
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                ),
            },
            egui::epaint::ClippedShape {
                transform_after_tessellation: egui::emath::TSTransform::IDENTITY,
                clip_rect: egui::Rect::EVERYTHING,
                shape: chrome.clone(),
            },
        ];
        assert!(replace_reader_texture(&mut shapes, previous, texture, plan));
        let egui::Shape::Mesh(body) = &shapes[0].shape else {
            panic!("expected body image mesh")
        };
        assert_eq!(body.texture_id, texture.id);
        assert_eq!(body.calc_bounds(), plan.rect);
        assert_eq!(shapes[0].clip_rect, plan.rect);
        assert_eq!(shapes[1].shape, chrome);
    }

    #[test]
    fn drag_keeps_only_a_prepared_texture_from_the_current_book() {
        let mut plan = ReaderFramePlan {
            rect: egui::Rect::NOTHING,
            scene_id: 3,
            scene_revision: 5,
            background: peniko::Color::WHITE,
            content_left: 0.0,
            preview_left: 0.0,
            reflow_pending: true,
            live_resize_preview: false,
        };
        assert!(hold_reader_texture(Some((3, 4)), plan));
        assert!(!hold_reader_texture(Some((2, 4)), plan));
        assert!(!hold_reader_texture(None, plan));
        plan.live_resize_preview = true;
        assert!(
            !hold_reader_texture(Some((3, 4)), plan),
            "scroll previews must draw the exposed area before reflow completes"
        );
        plan.live_resize_preview = false;
        plan.reflow_pending = false;
        assert!(!hold_reader_texture(Some((3, 4)), plan));
    }
}
