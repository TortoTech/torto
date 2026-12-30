#![allow(unsafe_code)]

use super::{Mask, Shape, Strip};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{E_INVALIDARG, HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

// Keep the existing native frame on Windows 11, including when Windows
// temporarily suppresses rounding. Only fall back for an unsupported attribute.
pub(crate) fn needs_custom_frame(hwnd: HWND) -> bool {
    let mut value = 0_i32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&mut value as *mut i32).cast(),
            size_of::<i32>() as u32,
        ) == E_INVALIDARG
    }
}

fn shadows_enabled() -> bool {
    let mut enabled = 1_i32;
    unsafe {
        SystemParametersInfoW(SPI_GETDROPSHADOW, 0, (&mut enabled as *mut i32).cast(), 0);
    }
    enabled != 0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Clip {
    Rounded(Shape),
    Fullscreen(i32, i32),
}

impl Clip {
    fn apply(self, hwnd: HWND) -> bool {
        unsafe {
            let region = match self {
                Self::Rounded(s) => {
                    // RoundRect excludes its last row and column.
                    let d = s.radius * 2;
                    CreateRoundRectRgn(0, 0, s.width + 1, s.height + 1, d, d)
                }
                // Clearing the region lets Win10 cut a few pixels from the
                // upper corners, even with the compositor's 1px overscan.
                Self::Fullscreen(w, h) => CreateRectRgn(0, 0, w, h),
            };
            if region.is_null() {
                return false;
            }
            // Only a successful SetWindowRgn transfers ownership to Windows.
            if SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
                return false;
            }
            true
        }
    }
}

pub(crate) struct Shadow {
    clip: Option<Clip>,
    mask: Option<Mask>,
    layers: Option<[Layer; 4]>,
    enabled: bool,
    active: bool,
}

impl Shadow {
    pub(crate) fn new(hwnd: HWND) -> Self {
        Self {
            clip: None,
            mask: None,
            layers: None,
            enabled: shadows_enabled(),
            active: unsafe { GetForegroundWindow() == hwnd },
        }
    }

    pub(crate) fn sync(&mut self, hwnd: HWND, fullscreen: bool, message: u32, wparam: usize) {
        let mut redraw = false;
        if message == WM_NCACTIVATE {
            redraw = self.active != (wparam != 0);
            self.active = wparam != 0;
        }
        if message == WM_SETTINGCHANGE {
            self.enabled = shadows_enabled();
        }
        if message == WM_DWMCOMPOSITIONCHANGED || message == WM_DISPLAYCHANGE {
            self.layers = None;
        }
        if !fullscreen && unsafe { IsZoomed(hwnd) != 0 } {
            self.layers = None;
            if self.clip.take().is_some() {
                unsafe {
                    SetWindowRgn(hwnd, null_mut(), 1);
                }
            }
            return;
        }
        if unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 } {
            self.layers = None;
            return;
        }
        let mut bounds = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut bounds) } == 0 {
            return;
        }
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        let clip = if fullscreen {
            Clip::Fullscreen(width, height)
        } else if let Some(shape) = Shape::new(width, height, unsafe { GetDpiForWindow(hwnd) }) {
            Clip::Rounded(shape)
        } else {
            self.layers = None;
            return;
        };
        if self.clip != Some(clip) {
            if !clip.apply(hwnd) {
                unsafe {
                    SetWindowRgn(hwnd, null_mut(), 1);
                }
                self.clip = None;
                self.layers = None;
                return;
            }
            self.clip = Some(clip);
            redraw = true;
        }
        let Clip::Rounded(shape) = clip else {
            self.layers = None;
            return;
        };
        if !self.enabled {
            self.layers = None;
            return;
        }
        if self.layers.is_none() {
            self.layers = make_layers();
            redraw = true;
        }
        let Some(layers) = self.layers.as_ref() else {
            return;
        };
        let strips = shape.strips();
        if redraw {
            if self.mask.as_ref().is_none_or(|m| m.radius != shape.radius) {
                self.mask = Some(Mask::new(shape.radius));
            }
            let mask = self.mask.as_ref().unwrap();
            for (layer, strip) in layers.iter().zip(strips) {
                if !layer.render(mask, strip, self.active) {
                    self.layers = None;
                    return;
                }
            }
        }
        // Keep the four siblings immediately behind this one window. Batch
        // moves so a rapid drag never presents one edge at the old position.
        if !place(layers, hwnd, bounds, strips) {
            self.layers = None;
        }
    }
}

struct Layer(HWND);
impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn make_layers() -> Option<[Layer; 4]> {
    // Owned popups are forced above their owner. These unowned tool windows
    // are destroyed on the UI thread with the main HWND's subclass instead.
    let new = || {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        (!hwnd.is_null()).then(|| Layer(hwnd))
    };
    Some([new()?, new()?, new()?, new()?])
}

fn place(layers: &[Layer; 4], hwnd: HWND, bounds: RECT, strips: [Strip; 4]) -> bool {
    unsafe {
        let mut batch = BeginDeferWindowPos(4);
        if batch.is_null() {
            return false;
        }
        for (layer, s) in layers.iter().zip(strips) {
            batch = DeferWindowPos(
                batch,
                layer.0,
                hwnd,
                bounds.left + s.x,
                bounds.top + s.y,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            if batch.is_null() {
                return false;
            }
        }
        EndDeferWindowPos(batch) != 0
    }
}

impl Layer {
    // UpdateLayeredWindow copies the surface. Keep no per-strip CPU bitmap
    // between updates; a move only needs the HWND and its new position.
    fn render(&self, mask: &Mask, s: Strip, active: bool) -> bool {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: s.width,
                biHeight: -s.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: if active { 255 } else { 161 },
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE {
            cx: s.width,
            cy: s.height,
        };
        let mut bits = null_mut();
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return false;
            }
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return false;
            }
            // The 32-bit top-down DIB has no scanline padding.
            mask.paint(
                s,
                std::slice::from_raw_parts_mut(
                    bits.cast::<u32>(),
                    s.width as usize * s.height as usize,
                ),
            );
            let old = SelectObject(dc, bitmap);
            let ok = !old.is_null()
                && UpdateLayeredWindow(
                    self.0,
                    null_mut(),
                    null(),
                    &size,
                    dc,
                    &POINT::default(),
                    0,
                    &blend,
                    ULW_ALPHA,
                ) != 0;
            if !old.is_null() {
                SelectObject(dc, old);
            }
            DeleteObject(bitmap);
            DeleteDC(dc);
            ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_window_fills_the_entire_rectangle_in_fullscreen() {
        let layers = make_layers().expect("four hidden popups");
        let hwnd = layers[0].0;
        let shape = Shape::new(960, 598, 96).unwrap();
        let assert_clip = |clip: Clip, has_corner: bool| {
            assert!(clip.apply(hwnd));
            unsafe {
                let region = CreateRectRgn(0, 0, 0, 0);
                assert!(!region.is_null());
                let kind = GetWindowRgn(hwnd, region);
                let corners = [(0, 0), (959, 0), (0, 597), (959, 597)]
                    .map(|(x, y)| PtInRegion(region, x, y) != 0);
                let center = PtInRegion(region, 480, 299);
                DeleteObject(region);
                assert_ne!(kind, 0);
                assert_ne!(center, 0);
                assert_eq!(corners, [has_corner; 4]);
            }
        };
        assert_clip(Clip::Rounded(shape), false);
        assert_clip(Clip::Fullscreen(960, 598), true);
        assert_clip(Clip::Rounded(shape), false);
    }

    #[test]
    fn shadow_windows_do_not_activate_or_outlive_their_frame() {
        let layers = make_layers().unwrap();
        let handles = layers.each_ref().map(|layer| layer.0);
        let shape = Shape::new(960, 598, 144).unwrap();
        let mask = Mask::new(shape.radius);
        for (layer, strip) in layers.iter().zip(shape.strips()) {
            let style = unsafe { GetWindowLongW(layer.0, GWL_EXSTYLE) } as u32;
            let flags = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;
            assert_eq!(style & flags, flags);
            assert!(layer.render(&mask, strip, true));
            assert!(layer.render(&mask, strip, false));
            let mut rect = RECT::default();
            assert_ne!(unsafe { GetWindowRect(layer.0, &mut rect) }, 0);
            assert_eq!(
                (rect.right - rect.left, rect.bottom - rect.top),
                (strip.width, strip.height)
            );
            assert_eq!(unsafe { IsWindowVisible(layer.0) }, 0);
        }
        drop(layers);
        assert!(handles.iter().all(|&h| unsafe { IsWindow(h) == 0 }));
    }
}
