//! Last-resort Windows renderer. An explicit CPU start never creates an instance,
//! surface or device. Secondary windows inherit this choice from the shelf.
use super::{
    Backend, DesktopApp, GpuState, ReaderFramePlan, ReaderPageTexture, RendererReady, SharedGpu,
    Stage, Startup, UiFrame, WindowFrameState, hold_reader_texture, physical_dimension, prepare_ui,
    raster::Raster, reader_scene_needs_render, replace_reader_texture, window_can_render,
};
use anyrender::{ImageRenderer, PaintScene};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use egui::{Color32, ColorImage, TextureId};
use rebook_windows_window_background::graphics;
use std::{sync::Arc, time::Instant};
use winit::{
    dpi::PhysicalSize,
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

const PAGE: TextureId = TextureId::User(u64::MAX);

pub(in crate::platform) enum SharedRenderer {
    Gpu(SharedGpu),
    Cpu,
}

pub(in crate::platform) enum WindowRenderer {
    Gpu(Box<GpuState>),
    Cpu(Box<Cpu>),
}

impl WindowRenderer {
    pub(in crate::platform) async fn new(window: Arc<Window>) -> Result<Self, String> {
        let backend = Backend::configured()?;
        if backend == Backend::Cpu {
            return Ok(Self::cpu(None));
        }
        match GpuState::start(window, backend).await {
            Ok(gpu) => Ok(Self::Gpu(Box::new(gpu))),
            Err(error) if backend.allows_fallback() => Ok(Self::cpu(Some(error))),
            Err(error) => Err(error),
        }
    }

    fn cpu(reason: Option<String>) -> Self {
        let mut startup = Startup::new();
        if let Some(error) = &reason {
            startup.log("gpu.cpu_fallback", error.clone());
        }
        startup.begin(Backend::Cpu);
        startup.record(
            Stage::Selected,
            "backend=Cpu type=Cpu renderer=VelloCPU+GDI".into(),
        );
        crate::smoke::stage("cpu: VelloCPU+GDI");
        Self::Cpu(Box::new(Cpu {
            startup: Some(startup),
            reason,
            ..Default::default()
        }))
    }

    pub(in crate::platform) fn shared(&self) -> SharedRenderer {
        match self {
            Self::Gpu(gpu) => SharedRenderer::Gpu(gpu.shared()),
            Self::Cpu(_) => SharedRenderer::Cpu,
        }
    }

    pub(in crate::platform) fn for_reader(
        window: Arc<Window>,
        shared: SharedRenderer,
    ) -> Result<Self, String> {
        match shared {
            SharedRenderer::Gpu(shared) => {
                GpuState::for_reader(window, shared).map(|gpu| Self::Gpu(Box::new(gpu)))
            }
            SharedRenderer::Cpu => Ok(Self::cpu(None)),
        }
    }

    pub(in crate::platform) fn prewarm_reader(
        &mut self,
        app: &DesktopApp,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if let Self::Gpu(gpu) = self {
            gpu.prewarm_reader(app, runtime, proxy);
        }
    }

    pub(in crate::platform) fn complete_prewarm(
        &mut self,
        message: RendererReady,
        expected: bool,
        runtime: &tokio::runtime::Runtime,
    ) {
        if let Self::Gpu(gpu) = self {
            gpu.complete_prewarm(message, expected, runtime);
        } else {
            runtime.spawn_blocking(move || drop(message));
        }
    }

    pub(in crate::platform) fn resize(&mut self, size: PhysicalSize<u32>) {
        if let Self::Gpu(gpu) = self {
            gpu.resize(size);
        }
    }

    pub(in crate::platform) fn set_clear_color(&mut self, color: wgpu::Color) {
        match self {
            Self::Gpu(gpu) => gpu.set_clear_color(color),
            Self::Cpu(cpu) => {
                cpu.clear = u32::from_le_bytes([
                    (color.b * 255.).round() as u8,
                    (color.g * 255.).round() as u8,
                    (color.r * 255.).round() as u8,
                    255,
                ])
            }
        }
    }

    pub(in crate::platform) fn reader_visibility(&mut self, hidden: bool) {
        match self {
            Self::Gpu(gpu) => gpu.reader_visibility(hidden),
            Self::Cpu(cpu) if hidden => cpu.drop_frame(),
            Self::Cpu(_) => {}
        }
    }

    pub(in crate::platform) fn reader_memory_warning(&mut self) {
        match self {
            Self::Gpu(gpu) => gpu.reader_memory_warning(),
            Self::Cpu(cpu) => cpu.drop_frame(),
        }
    }

    pub(in crate::platform) fn cleanup_deadline(&self) -> Option<Instant> {
        match self {
            Self::Gpu(gpu) => gpu.cleanup_deadline(),
            Self::Cpu(_) => None,
        }
    }

    pub(in crate::platform) fn cleanup_if_due(&mut self) {
        if let Self::Gpu(gpu) = self {
            gpu.cleanup_if_due();
        }
    }

    pub(in crate::platform) fn release_offscreen_covers(
        &mut self,
        app: &mut DesktopApp,
        ctx: &egui::Context,
    ) {
        match self {
            Self::Gpu(gpu) => gpu.release_offscreen_covers(app, ctx),
            Self::Cpu(cpu) => {
                for id in app.release_offscreen_covers(ctx) {
                    cpu.raster.remove(id);
                }
            }
        }
    }

    pub(in crate::platform) fn render(
        &mut self,
        window: &Window,
        app: &mut DesktopApp,
        ctx: &egui::Context,
        state: &mut egui_winit::State,
        native: &mut Option<rebook_windows_text_input::TextInput>,
    ) -> Result<(), String> {
        match self {
            Self::Gpu(gpu) => gpu.render(window, app, ctx, state, native),
            Self::Cpu(cpu) => {
                cpu.render(window, app, ctx, state, native)
                    .map_err(|error| match &cpu.reason {
                        Some(reason) => format!("CPU: {error}\n{reason}"),
                        None => format!("CPU: {error}"),
                    })
            }
        }
    }
}

#[derive(Default)]
pub(in crate::platform) struct Cpu {
    raster: Raster,
    clear: u32,
    page: Option<Page>,
    startup: Option<Startup>,
    reason: Option<String>,
}

struct Page {
    texture: ReaderPageTexture,
    image: Arc<ColorImage>,
    rendered: (u64, u64),
    scale: f32,
}

pub(super) fn page_image(
    app: &mut DesktopApp,
    plan: ReaderFramePlan,
    scale: f32,
    [width, height]: [u32; 2],
    previous: Option<Arc<ColorImage>>,
) -> Result<Arc<ColorImage>, String> {
    let size = [width as usize, height as usize];
    // Vello CPU dimensions are u16. Reject oversize input before narrowing.
    if width > u32::from(u16::MAX)
        || height > u32::from(u16::MAX)
        || u64::from(width) * u64::from(height) > 64 * 1024 * 1024
    {
        return Err("Page exceeds software renderer limits".into());
    }
    let scene = app
        .cpu_reader_scene(scale)
        .ok_or("Reader disappeared during frame")?;
    let mut image = previous
        .filter(|image| image.size == size)
        .unwrap_or_else(|| Arc::new(ColorImage::filled(size, Color32::TRANSPARENT)));
    let mut renderer = VelloCpuImageRenderer::new(width, height);
    renderer.render(
        |target| {
            target.fill(
                peniko::Fill::NonZero,
                kurbo::Affine::IDENTITY,
                plan.background,
                None,
                &kurbo::Rect::new(0., 0., f64::from(width), f64::from(height)),
            );
            target.append_scene(scene, kurbo::Affine::scale(f64::from(scale)));
        },
        bytemuck::cast_slice_mut(&mut Arc::make_mut(&mut image).pixels),
    );
    Ok(image)
}

impl Cpu {
    fn drop_frame(&mut self) {
        self.raster.pixels = Vec::new();
        self.page = None;
    }

    fn update_page(
        &mut self,
        app: &mut DesktopApp,
        plan: ReaderFramePlan,
        scale: f32,
    ) -> Result<(), String> {
        let width = physical_dimension(plan.rect.width(), scale);
        let height = physical_dimension(plan.rect.height(), scale);
        let size = [width as usize, height as usize];
        if let Some(page) = &self.page {
            let rendered = Some(page.rendered);
            if hold_reader_texture(rendered, plan)
                || (page.image.size == size
                    && page.scale == scale
                    && !reader_scene_needs_render(rendered, plan))
            {
                return Ok(());
            }
        }
        let previous = self.page.take().map(|page| page.image);
        let image = page_image(app, plan, scale, [width, height], previous)?;
        self.page = Some(Page {
            texture: ReaderPageTexture {
                id: PAGE,
                size: plan.rect.size(),
                content_left: plan.content_left,
            },
            image,
            rendered: (plan.scene_id, plan.scene_revision),
            scale,
        });
        Ok(())
    }

    fn render(
        &mut self,
        window: &Window,
        app: &mut DesktopApp,
        ctx: &egui::Context,
        state: &mut egui_winit::State,
        native: &mut Option<rebook_windows_text_input::TextInput>,
    ) -> Result<(), String> {
        if !window_can_render(window) {
            return Ok(());
        }
        let frame = WindowFrameState::capture(window);
        let previous = self.page.as_ref().map(|page| page.texture);
        let UiFrame {
            mut output,
            plan,
            pixels_per_point: scale,
            ..
        } = prepare_ui(
            window,
            app,
            ctx,
            state,
            previous,
            Some(8192),
            Instant::now(),
            native,
        );
        self.raster.update(&mut output.textures_delta)?;
        // Apply atlas updates even if this frame was invalidated by a resize.
        let result = if frame != WindowFrameState::capture(window) {
            window.request_redraw();
            Ok(())
        } else {
            let ready = if let Some(plan) = plan {
                self.update_page(app, plan, scale)?;
                if let (Some(old), Some(page)) = (previous, &self.page) {
                    replace_reader_texture(&mut output.shapes, old.id, page.texture, plan)
                } else {
                    window.request_redraw();
                    false
                }
            } else {
                self.page = None;
                false
            };
            let jobs = ctx.tessellate(output.shapes, scale);
            let size = frame.size;
            self.raster.paint(
                [size.width as usize, size.height as usize],
                scale,
                self.clear,
                &jobs,
                self.page.as_ref().map(|p| (PAGE, &p.image)),
            )?;
            self.present(window, app, ctx, size, ready)
        };
        for id in output.textures_delta.free.drain() {
            self.raster.remove(id);
        }
        result
    }

    fn present(
        &mut self,
        window: &Window,
        app: &mut DesktopApp,
        ctx: &egui::Context,
        size: PhysicalSize<u32>,
        ready: bool,
    ) -> Result<(), String> {
        if window.inner_size() != size {
            window.request_redraw();
            return Ok(());
        }
        let RawWindowHandle::Win32(handle) =
            window.window_handle().map_err(|e| e.to_string())?.as_raw()
        else {
            return Err("Missing Win32 window handle".into());
        };
        window.pre_present_notify();
        graphics::present(
            handle.hwnd.get(),
            size.width,
            size.height,
            &self.raster.pixels,
        )
        .map_err(|e| format!("GDI presentation: {e}"))?;
        if let Some(startup) = self.startup.take() {
            startup.record(Stage::FirstPresent, "backend=Cpu".into());
            self.reason = None;
        }
        crate::updater::portable::frame_presented();
        app.record_open_presentation(ready, ctx);
        if crate::smoke::enabled() {
            let client = window.inner_size();
            let rows = self.raster.pixels.len() / size.width as usize;
            crate::smoke::validate_presentation(
                [client.width, client.height],
                [size.width, size.height],
                [size.width, rows as u32],
            )?;
            if ready || !crate::smoke::expects_book() {
                crate::smoke::check_cpu_frame(&self.raster.pixels, size.width, size.height)?;
            }
            if app.reader_expected() == crate::smoke::expects_book()
                || app.startup_error().is_some()
            {
                crate::smoke::presented(ready, app.startup_error())?;
            }
        }
        Ok(())
    }
}
