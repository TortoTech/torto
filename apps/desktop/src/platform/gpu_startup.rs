//! Select backends before wgpu loads any drivers. Only the startup path emits these events.
use crate::diagnostics::{self, Field};
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Auto,
    Dx12,
    Vulkan,
    #[cfg(any(windows, test))]
    Warp,
    #[cfg(any(windows, test))]
    Cpu,
}

impl Backend {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "dx12" => Ok(Self::Dx12),
            "vulkan" => Ok(Self::Vulkan),
            #[cfg(any(windows, test))]
            "warp" => Ok(Self::Warp),
            #[cfg(any(windows, test))]
            "cpu" => Ok(Self::Cpu),
            _ => Err("TORTO_GPU_BACKEND 仅支持 auto、dx12、vulkan、warp 或 cpu".into()),
        }
    }

    pub(crate) fn configured() -> Result<Self, String> {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(value) = std::env::var_os("TORTO_GPU_BACKEND") {
            let backend = Self::parse(&value.to_string_lossy());
            #[cfg(target_os = "linux")]
            if !matches!(backend, Ok(Self::Auto | Self::Vulkan)) {
                return Err("TORTO_GPU_BACKEND on Linux supports auto or vulkan".into());
            }
            return backend;
        }
        Self::parse("")
    }

    #[cfg(any(windows, test))]
    pub(crate) fn can_retry_dx12(self, tried_dx12: bool) -> bool {
        self == Self::Auto && !tried_dx12
    }

    #[cfg(any(windows, test))]
    pub(super) fn allows_fallback(self) -> bool {
        self == Self::Auto
    }

    fn descriptor(self) -> wgpu::InstanceDescriptor {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        match self {
            Self::Auto => {}
            #[cfg(any(windows, test))]
            Self::Warp => {
                descriptor.backends = wgpu::Backends::DX12;
                // Old system WARP drivers may lack the shader model required by DXC.
                descriptor.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
            }
            #[cfg(any(windows, test))]
            Self::Cpu => unreachable!("CPU presentation never creates a wgpu instance"),
            Self::Dx12 => descriptor.backends = wgpu::Backends::DX12,
            Self::Vulkan => descriptor.backends = wgpu::Backends::VULKAN,
        }
        descriptor
    }

    pub(super) fn instance(self) -> wgpu::Instance {
        #[cfg(windows)]
        return rebook_windows_window_background::graphics::instance(self.descriptor());
        #[cfg(not(windows))]
        wgpu::Instance::new(self.descriptor())
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) enum Stage {
    Instance,
    Surface,
    Adapter,
    Selected,
    Device,
    Configure,
    Renderer,
    FirstPresent,
}

impl Stage {
    pub(crate) fn event(self) -> &'static str {
        match self {
            Self::Instance => "gpu.instance",
            Self::Surface => "gpu.surface",
            Self::Adapter => "gpu.adapter",
            Self::Selected => "gpu.adapter_selected",
            Self::Device => "gpu.device",
            Self::Configure => "gpu.configure",
            Self::Renderer => "gpu.renderer",
            Self::FirstPresent => "gpu.first_present",
        }
    }
}

pub(super) struct Startup {
    tx: mpsc::Sender<(&'static str, String, u64)>,
    started: std::time::Instant,
    pub(super) tried_dx12: bool,
    #[cfg(windows)]
    backend: Backend,
    #[cfg(windows)]
    automatic: bool,
}

impl Startup {
    pub(super) fn new() -> Self {
        diagnostics::startup_step("window_setup_ms");
        let timings = diagnostics::take_startup_timings();
        let (tx, rx) = mpsc::channel::<(&'static str, String, u64)>();
        // The last sender is dropped after presentation or error.
        let _ = std::thread::Builder::new()
            .name("gpu-startup-log".into())
            .spawn(move || {
                if !timings.is_empty() {
                    diagnostics::log("startup.timing", &timings);
                }
                for (event, detail, elapsed_ms) in rx {
                    diagnostics::log(
                        event,
                        &[
                            Field::U64("elapsed_ms", elapsed_ms),
                            Field::Detail("detail", &detail),
                        ],
                    );
                }
            });
        Self {
            tx,
            started: std::time::Instant::now(),
            tried_dx12: false,
            #[cfg(windows)]
            backend: Backend::Auto,
            #[cfg(windows)]
            automatic: false,
        }
    }

    pub(super) fn begin(&mut self, backend: Backend) {
        diagnostics::startup::event(match backend {
            Backend::Auto => "gpu.request.auto",
            Backend::Dx12 => "gpu.request.dx12",
            Backend::Vulkan => "gpu.request.vulkan",
            #[cfg(any(windows, test))]
            Backend::Warp => "gpu.request.warp",
            #[cfg(any(windows, test))]
            Backend::Cpu => "gpu.request.cpu",
        });
        self.tried_dx12 |= backend == Backend::Dx12;
        #[cfg(windows)]
        {
            self.backend = backend;
            self.automatic |= backend == Backend::Auto;
            self.tried_dx12 |= backend == Backend::Warp;
        }
        self.record(Stage::Instance, format!("requested={backend:?}"));
    }

    pub(super) fn record(&self, stage: Stage, detail: String) {
        // Keep the last actual milestone even if a driver dump is queued
        // afterwards. No free-form driver or renderer strings are captured.
        diagnostics::startup::event(stage.event());
        #[cfg(windows)]
        crate::startup_watch::record(stage, &detail, self.tried_dx12);
        self.log(stage.event(), detail);
    }

    // Driver details don't belong in the bounded crash-observer pipe.
    pub(super) fn log(&self, event: &'static str, detail: String) {
        let _ = self
            .tx
            .send((event, detail, self.started.elapsed().as_millis() as u64));
    }

    pub(super) async fn request(
        &mut self,
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        fallback: bool,
    ) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
        #[cfg(windows)]
        let warp = self.backend == Backend::Warp;
        #[cfg(not(windows))]
        let warp = false;
        self.record(Stage::Adapter, format!("fallback={fallback} warp={warp}"));
        // Isolated smoke profiles can exercise the complete recovery chain
        // on a machine with working drivers. Never change regular launches.
        #[cfg(windows)]
        if crate::smoke::enabled() && std::env::var_os("TORTO_SMOKE_NO_ADAPTERS").is_some() {
            return Err("adapter: simulated empty adapter list".into());
        }
        let adapter = async {
            #[cfg(windows)]
            if warp {
                return rebook_windows_window_background::graphics::warp(instance, surface).await;
            }
            instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: if fallback {
                        wgpu::PowerPreference::LowPower
                    } else {
                        wgpu::PowerPreference::HighPerformance
                    },
                    compatible_surface: Some(surface),
                    force_fallback_adapter: fallback,
                    ..Default::default()
                })
                .await
                .map_err(|e| format!("adapter: {e}"))
        }
        .await?;
        let info = adapter.get_info();
        diagnostics::startup::adapter(info.backend.to_str(), info.vendor, info.device);
        self.tried_dx12 |= info.backend == wgpu::Backend::Dx12;
        self.record(
            Stage::Selected,
            format!(
                "backend={:?} type={:?} fallback={} adapter={} driver={} {}",
                info.backend,
                info.device_type,
                fallback || warp,
                info.name,
                info.driver,
                info.driver_info
            ),
        );
        // Some systems expose WARP even to a regular high-performance
        // request. Prefer native CPU rendering over a software GPU.
        #[cfg(windows)]
        if self.automatic && info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!("software adapter: {}", info.name));
        }
        self.record(Stage::Device, String::new());
        let (device, queue) = adapter
            .request_device(descriptor)
            .await
            .map_err(|e| format!("device: {e}"))?;
        Ok((adapter, device, queue))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_are_exclusive_before_driver_initialization() {
        for value in ["", " auto ", "AUTO"] {
            assert_eq!(
                Backend::parse(value).unwrap().descriptor().backends,
                wgpu::InstanceDescriptor::new_without_display_handle().backends
            );
        }
        assert_eq!(
            Backend::parse(" DX12 ").unwrap().descriptor().backends,
            wgpu::Backends::DX12
        );
        assert_eq!(
            Backend::parse("Vulkan").unwrap().descriptor().backends,
            wgpu::Backends::VULKAN
        );
        assert!(Backend::parse("dx12,vulkan").is_err());
        assert!(Backend::parse("unknown").is_err());
        assert_eq!(Backend::parse(" CPU ").unwrap(), Backend::Cpu);
        let warp = Backend::parse("warp").unwrap().descriptor();
        assert_eq!(warp.backends, wgpu::Backends::DX12);
        assert!(matches!(
            warp.backend_options.dx12.shader_compiler,
            wgpu::Dx12Compiler::Fxc
        ));
        assert!(Backend::Auto.allows_fallback());
        for backend in [Backend::Dx12, Backend::Vulkan, Backend::Warp, Backend::Cpu] {
            assert!(!backend.allows_fallback());
            assert!(!backend.can_retry_dx12(false));
        }
    }
}
