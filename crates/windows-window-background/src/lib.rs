#![deny(unsafe_code)]

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, WM_ERASEBKGND, WM_NCDESTROY};

    const SUBCLASS_ID: usize = 0x544f_4247;

    struct BackgroundState {
        color: Arc<AtomicU32>,
    }

    /// Keeps the native resize background color synchronized with the GPU clear color.
    pub struct WindowBackground {
        color: Arc<AtomicU32>,
    }

    impl WindowBackground {
        /// Installs a Win32 subclass that erases only the invalidated client region.
        pub fn install(hwnd: isize, rgb: [u8; 3]) -> io::Result<Self> {
            if hwnd == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "window handle must not be null",
                ));
            }
            let color = Arc::new(AtomicU32::new(colorref(rgb)));
            let state = Box::new(BackgroundState {
                color: Arc::clone(&color),
            });
            let state_ptr = Box::into_raw(state);
            let installed = unsafe {
                SetWindowSubclass(
                    hwnd as HWND,
                    Some(background_subclass_proc),
                    SUBCLASS_ID,
                    state_ptr as usize,
                )
            };
            if installed == 0 {
                unsafe {
                    drop(Box::from_raw(state_ptr));
                }
                return Err(io::Error::last_os_error());
            }
            Ok(Self { color })
        }

        pub fn set_color(&self, rgb: [u8; 3]) {
            self.color.store(colorref(rgb), Ordering::Relaxed);
        }
    }

    const fn colorref([red, green, blue]: [u8; 3]) -> u32 {
        (red as u32) | ((green as u32) << 8) | ((blue as u32) << 16)
    }

    unsafe extern "system" fn background_subclass_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _subclass_id: usize,
        state_ptr: usize,
    ) -> LRESULT {
        if message == WM_NCDESTROY {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(background_subclass_proc), SUBCLASS_ID);
                drop(Box::from_raw(state_ptr as *mut BackgroundState));
                return DefSubclassProc(hwnd, message, wparam, lparam);
            }
        }
        if message == WM_ERASEBKGND {
            let state = unsafe { &*(state_ptr as *const BackgroundState) };
            let mut client_rect = RECT::default();
            let brush = unsafe { CreateSolidBrush(state.color.load(Ordering::Relaxed)) };
            if !brush.is_null() {
                let client_rect_available = unsafe { GetClientRect(hwnd, &mut client_rect) } != 0;
                let filled = client_rect_available
                    && unsafe { FillRect(wparam as _, &client_rect, brush) } != 0;
                unsafe {
                    DeleteObject(brush);
                }
                if filled {
                    // FillRect observes the update-region clip on the WM_ERASEBKGND
                    // HDC, so existing GPU content is retained while only newly
                    // exposed resize pixels receive the themed fallback color.
                    return 1;
                }
            }
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    /// Returns the monitor work area `(left, top, width, height)` excluding the taskbar.
    pub fn monitor_work_area(hmonitor: isize) -> Option<(i32, i32, u32, u32)> {
        #[repr(C)]
        struct MonitorInfo {
            cb_size: u32,
            rc_monitor: RECT,
            rc_work: RECT,
            dw_flags: u32,
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
        }
        let mut info = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: RECT::default(),
            rc_work: RECT::default(),
            dw_flags: 0,
        };
        if unsafe { GetMonitorInfoW(hmonitor, &mut info) } != 0 {
            let w = (info.rc_work.right - info.rc_work.left).max(1) as u32;
            let h = (info.rc_work.bottom - info.rc_work.top).max(1) as u32;
            Some((info.rc_work.left, info.rc_work.top, w, h))
        } else {
            None
        }
    }

    /// Directly set the final outer window rectangle in physical screen coordinates,
    /// avoiding winit's `request_inner_size` re-adding Win32 `WS_CAPTION` / `WS_THICKFRAME`
    /// borders after `WM_NCCALCSIZE` has already made the client area fill the window.
    pub fn set_outer_rect(hwnd: isize, x: i32, y: i32, width: u32, height: u32) {
        const SWP_NOZORDER: u32 = 0x0004;
        const SWP_NOACTIVATE: u32 = 0x0010;
        const SWP_FRAMECHANGED: u32 = 0x0020;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetWindowPos(
                hwnd: isize,
                hwnd_insert_after: isize,
                x: i32,
                y: i32,
                cx: i32,
                cy: i32,
                flags: u32,
            ) -> i32;
        }
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                0,
                x,
                y,
                width.max(1) as i32,
                height.max(1) as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::colorref;

        #[test]
        fn converts_rgb_to_win32_colorref() {
            assert_eq!(colorref([0x12, 0x34, 0x56]), 0x0056_3412);
        }
    }
}

#[cfg(target_os = "windows")]
pub use windows::{WindowBackground, monitor_work_area, set_outer_rect};

#[cfg(target_os = "windows")]
mod frame;
#[cfg(any(target_os = "windows", test))]
mod maximize;
#[cfg(any(target_os = "windows", test))]
mod shadow;
#[cfg(target_os = "windows")]
pub use frame::{FrameLayout, WindowFrame, WindowPlacement};

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub mod instance;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod reveal;
#[cfg(target_os = "windows")]
pub use reveal::reveal_in_explorer;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod memory;
#[cfg(target_os = "windows")]
pub use memory::process_memory;
#[cfg(all(target_os = "windows", feature = "memory-profiling"))]
pub use memory::{ProcessHeapStats, process_heap_stats};

#[cfg(feature = "memory-profiling")]
#[allow(unsafe_code)]
mod allocation;
#[cfg(feature = "memory-profiling")]
pub use allocation::{CountingAllocator, rust_allocation_bytes};

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub mod startup;

#[cfg(windows)]
#[allow(unsafe_code)]
pub mod graphics;
