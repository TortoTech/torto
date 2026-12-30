//! Windows startup telemetry, WARP selection and CPU presentation.
use std::{cell::RefCell, error::Error, io};
use wgpu::hal::{self, Instance as _, api::Dx12};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ADAPTER_DESC2, DXGI_ERROR_NOT_FOUND, IDXGIAdapter1, IDXGIDevice,
};
use windows::core::Interface;
use windows_sys::Win32::{
    Graphics::Gdi::{BI_RGB, BITMAPINFO, DIB_RGB_COLORS, GetDC, ReleaseDC, SetDIBitsToDevice},
    UI::{
        HiDpi::GetDpiForSystem,
        WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN},
    },
};

// wgpu's native enumeration is synchronous. Telemetry accepts a plain function
// pointer, so collect on the calling thread and drain once per startup attempt.
thread_local! {
    static MESSAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn take_diagnostics() -> Vec<String> {
    MESSAGES.take()
}

fn report(message: String) {
    MESSAGES.with_borrow_mut(|messages| {
        if messages.len() < 20 && !messages.contains(&message) {
            messages.push(message);
        }
    });
}

fn name(description: &[u16]) -> String {
    String::from_utf16_lossy(description.split(|c| *c == 0).next().unwrap_or_default())
        .replace(char::is_control, " ")
}

fn driver(version: Result<[u16; 4], windows::core::HRESULT>) -> String {
    match version {
        Ok([a, b, c, d]) => format!("{a}.{b}.{c}.{d}"),
        Err(hr) => format!("unavailable (0x{:08X})", hr.0),
    }
}

fn exposed(
    desc: &DXGI_ADAPTER_DESC2,
    version: Result<[u16; 4], windows::core::HRESULT>,
    result: hal::D3D12ExposeAdapterResult,
) {
    use hal::D3D12ExposeAdapterResult::*;
    let reason = match result {
        CreateDeviceError(hal::dx12::CreateDeviceError::D3D12CreateDevice(hr)) => {
            format!("D3D12CreateDevice(FL11_0) HRESULT=0x{:08X}", hr.0)
        }
        CreateDeviceError(e) => e.to_string(),
        UnknownFeatureLevel(level) => format!("unknown feature level 0x{level:X}"),
        ResourceBindingTier2Requirement => "requires resource binding tier 2".into(),
        ShaderModel6Requirement => "requires shader model 6".into(),
        Success(level, shader) => format!("feature={level:?} shader={shader:?}"),
    };
    report(format!(
        "D3D12 {} {:04X}:{:04X} driver={} {reason}",
        name(&desc.Description),
        desc.VendorId,
        desc.DeviceId,
        driver(version)
    ));
}

fn init<A: hal::Api>(desc: &hal::InstanceDescriptor) -> Result<A::Instance, hal::InstanceError> {
    // SAFETY: same descriptor and initialization as InstanceBuilder::try_add_hal.
    unsafe { A::Instance::init(desc) }.inspect_err(|err| {
        let mut reason = format!("{:?}: {err}", A::VARIANT);
        // Loader errors may contain paths. Only retain numeric OS or Vulkan codes.
        let mut source = err.source();
        while let Some(cause) = source {
            if let Some(code) = cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
            {
                reason.push_str(&format!(" OS={code}"));
            } else {
                let message = cause.to_string();
                if message.starts_with("ERROR_")
                    && message
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    reason.push_str(&format!(" {message}"));
                }
            }
            source = cause.source();
        }
        report(reason);
    })
}

pub fn instance(descriptor: wgpu::InstanceDescriptor) -> wgpu::Instance {
    let telemetry = hal::Telemetry {
        d3d12_expose_adapter: exposed,
    };
    let mut builder =
        wgpu::wgc::instance::InstanceBuilder::new("torto", descriptor, Some(telemetry));
    builder.try_add_custom_hal(hal::api::Vulkan, init::<hal::api::Vulkan>);
    builder.try_add_custom_hal(Dx12, init::<Dx12>);
    wgpu::Instance::from_core(builder.build())
}

pub fn inventory(instance: &wgpu::Instance) {
    // SAFETY: the instance owns this factory. All COM objects are borrowed
    // for the duration of this call or returned as owned interface pointers.
    unsafe {
        let Some(dx) = instance.as_hal::<Dx12>() else {
            return;
        };
        let factory = dx.raw_factory4();
        for index in 0..8 {
            match factory.EnumAdapters1(index) {
                Ok(adapter) => match adapter.GetDesc1() {
                    Ok(desc) => {
                        let version = adapter
                            .CheckInterfaceSupport(&IDXGIDevice::IID)
                            .map(|v| {
                                [
                                    (v >> 48) as u16,
                                    (v >> 32) as u16,
                                    (v >> 16) as u16,
                                    v as u16,
                                ]
                            })
                            .map_err(|e| e.code());
                        report(format!(
                            "DXGI[{index}] {} {:04X}:{:04X} driver={}",
                            name(&desc.Description),
                            desc.VendorId,
                            desc.DeviceId,
                            driver(version)
                        ));
                    }
                    Err(e) => report(format!("DXGI[{index}] GetDesc1: {:?}", e.code())),
                },
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                    if index == 0 {
                        report("DXGI: no adapters".into());
                    }
                    break;
                }
                Err(e) => {
                    report(format!("EnumAdapters1: {:?}", e.code()));
                    break;
                }
            }
        }
    }
}

/// Match by adapter LUID, never by localized device name or enumeration order.
/// A DXGI driver that fails wgpu's capability checks must not be used.
pub async fn warp(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
) -> Result<wgpu::Adapter, String> {
    // SAFETY: no raw handles outlive the owning instance/adapter.
    let luid = unsafe {
        let dx = instance.as_hal::<Dx12>().ok_or("DX12 unavailable")?;
        let warp: IDXGIAdapter1 = dx
            .raw_factory4()
            .EnumWarpAdapter()
            .map_err(|e| format!("EnumWarpAdapter: {:?}", e.code()))?;
        warp.GetDesc1()
            .map_err(|e| format!("WARP GetDesc1: {:?}", e.code()))?
            .AdapterLuid
    };
    for adapter in instance.enumerate_adapters(wgpu::Backends::DX12).await {
        // SAFETY: the guard lives until the descriptor has been copied.
        let matches = unsafe {
            adapter
                .as_hal::<Dx12>()
                .and_then(|hal| hal.as_raw().GetDesc1().ok())
                .is_some_and(|desc| desc.AdapterLuid == luid)
        };
        if matches {
            return adapter
                .is_surface_supported(surface)
                .then_some(adapter)
                .ok_or_else(|| "WARP cannot present to this window".into());
        }
    }
    Err("DXGI WARP not exposed by wgpu".into())
}

pub fn display() -> (u32, u32, f32) {
    // SAFETY: these APIs require no handles or pointers.
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN).max(1) as u32,
            GetSystemMetrics(SM_CYSCREEN).max(1) as u32,
            GetDpiForSystem().max(96) as f32 / 96.,
        )
    }
}

/// Present a top-down, tightly packed BGRX image on the window's UI thread.
pub fn present(hwnd: isize, width: u32, height: u32, pixels: &[u32]) -> io::Result<()> {
    if hwnd == 0
        || width == 0
        || height == 0
        || width > i32::MAX as u32
        || height > i32::MAX as u32
        || (width as usize).checked_mul(height as usize) != Some(pixels.len())
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut info = BITMAPINFO::default();
    let header = &mut info.bmiHeader;
    header.biSize = std::mem::size_of_val(header) as u32;
    header.biWidth = width as i32;
    header.biHeight = -(height as i32);
    header.biPlanes = 1;
    header.biBitCount = 32;
    header.biCompression = BI_RGB;
    // SAFETY: 32bpp rows require no padding, and the slice covers every row.
    // The DC is released on the same thread, even on a failed blit.
    unsafe {
        let dc = GetDC(hwnd as _);
        if dc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let lines = SetDIBitsToDevice(
            dc,
            0,
            0,
            width,
            height,
            0,
            0,
            0,
            height,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
        let result = if lines == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        ReleaseDC(hwnd as _, dc);
        result
    }
}
