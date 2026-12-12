//! Select backends before wgpu loads any drivers. Only the startup path emits these events.
use crate::diagnostics::{self, Field};
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Auto,
    Dx12,
    Vulkan,
}

impl Backend {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "dx12" => Ok(Self::Dx12),
            "vulkan" => Ok(Self::Vulkan),
            _ => Err("TORTO_GPU_BACKEND 仅支持 auto、dx12 或 vulkan".into()),
        }
    }

    pub(crate) fn configured() -> Result<Self, String> {
        #[cfg(windows)]
        if let Some(value) = std::env::var_os("TORTO_GPU_BACKEND") {
            return Self::parse(&value.to_string_lossy());
        }
        Self::parse("")
    }

    fn descriptor(self) -> wgpu::InstanceDescriptor {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        match self {
            Self::Auto => {}
            Self::Dx12 => descriptor.backends = wgpu::Backends::DX12,
            Self::Vulkan => descriptor.backends = wgpu::Backends::VULKAN,
        }
        descriptor
    }

    pub(super) fn instance(self) -> wgpu::Instance {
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
    tx: mpsc::Sender<(Stage, String)>,
}

impl Startup {
    pub(super) fn new(backend: Backend) -> Self {
        let (tx, rx) = mpsc::channel::<(Stage, String)>();
        // At most two attempts. The last sender is dropped after presentation or error.
        let _ = std::thread::Builder::new()
            .name("gpu-startup-log".into())
            .spawn(move || {
                for (stage, detail) in rx {
                    diagnostics::log(stage.event(), &[Field::Detail("detail", &detail)]);
                }
            });
        let startup = Self { tx };
        startup.record(Stage::Instance, format!("requested={backend:?}"));
        startup
    }

    pub(super) fn record(&self, stage: Stage, detail: String) {
        #[cfg(windows)]
        crate::startup_watch::record(stage, &detail);
        let _ = self.tx.send((stage, detail));
    }

    pub(super) async fn request(
        &self,
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'_>,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        fallback: bool,
    ) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
        self.record(Stage::Adapter, format!("fallback={fallback}"));
        let adapter = instance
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
            .map_err(|e| format!("adapter: {e}"))?;
        let info = adapter.get_info();
        self.record(
            Stage::Selected,
            format!(
                "backend={:?} type={:?} fallback={fallback} adapter={} driver={} {}",
                info.backend, info.device_type, info.name, info.driver, info.driver_info
            ),
        );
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
    }
}
