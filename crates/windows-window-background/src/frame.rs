#![allow(unsafe_code)]
use windows_sys::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
// Win32 behavior for a client-drawn caption, retaining standard window styles.

use crate::shadow::{Shadow, needs_custom_frame};
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMNCRP_ENABLED, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const SUBCLASS_ID: usize = 0x544f_4652;

#[derive(Clone, Default)]
pub struct FrameLayout {
    pub fullscreen: bool,
    pub header: Option<[i32; 4]>,
    pub excluded: Vec<[i32; 4]>,
    pub buttons: [Option<[i32; 4]>; 3],
    pub drag_enabled: bool,
}

impl FrameLayout {
    fn has_button(&self, index: usize) -> bool {
        !self.fullscreen && self.buttons[index].is_some()
    }
}

#[derive(Default)]
struct State {
    layout: Mutex<FrameLayout>,
    hovered: AtomicU32,
    header_hovered: AtomicBool,
    pressed: AtomicU32,
    restore_border: AtomicBool,
    maximized: AtomicBool,
    custom_frame: bool,
}

// HWNDs belong to this UI thread. The last WindowFrame can outlive the
// subclass, so keep the shadow windows out of the shared layout state.
struct Subclass {
    state: Arc<State>,
    shadow: Option<Rc<RefCell<Shadow>>>,
}

pub struct WindowPlacement(WINDOWPLACEMENT);

pub struct WindowFrame {
    hwnd: isize,
    state: Arc<State>,
}
impl WindowFrame {
    pub fn install(hwnd: isize) -> io::Result<Self> {
        if hwnd == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid HWND"));
        }
        let state = Arc::new(State {
            custom_frame: needs_custom_frame(hwnd as HWND),
            ..Default::default()
        });
        let pointer = Box::into_raw(Box::new(Subclass {
            state: Arc::clone(&state),
            shadow: state
                .custom_frame
                .then(|| Rc::new(RefCell::new(Shadow::new(hwnd as HWND)))),
        }));
        if unsafe {
            SetWindowSubclass(hwnd as HWND, Some(procedure), SUBCLASS_ID, pointer as usize)
        } == 0
        {
            unsafe {
                drop(Box::from_raw(pointer));
            }
            return Err(io::Error::last_os_error());
        }
        // Keep WS_THICKFRAME/WS_CAPTION so snapping, system menus and dragging a
        // maximized window still use Windows' own implementation.
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        apply_dwm_frame(hwnd as HWND, false, state.custom_frame);
        Ok(Self { hwnd, state })
    }
    pub fn save_placement(&self) -> io::Result<WindowPlacement> {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(self.hwnd as HWND, &mut placement) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(WindowPlacement(placement))
    }
    pub fn restore_placement(&self, placement: &WindowPlacement) {
        unsafe {
            SetWindowPlacement(self.hwnd as HWND, &placement.0);
        }
    }
    pub fn set_layout(&self, layout: FrameLayout) {
        // A resize/fullscreen transition can move the caption beneath a stationary
        // pointer without delivering another mouse move. Reconcile hover too.
        let hwnd = self.hwnd as HWND;
        let mut point = POINT::default();
        let over_window =
            unsafe { GetCursorPos(&mut point) } != 0 && unsafe { WindowFromPoint(point) } == hwnd;
        unsafe {
            ScreenToClient(hwnd, &mut point);
        }
        let header_hovered = over_window && layout.header.is_some_and(|rect| contains(rect, point));
        if self
            .state
            .header_hovered
            .swap(header_hovered, Ordering::Relaxed)
            != header_hovered
        {
            unsafe {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        let hovered = if over_window && !layout.fullscreen {
            layout
                .buttons
                .iter()
                .position(|rect| rect.is_some_and(|rect| contains(rect, point)))
                .map_or(0, |index| [HTMINBUTTON, HTMAXBUTTON, HTCLOSE][index])
        } else {
            0
        };
        let hovered_button_removed = self
            .hovered_button()
            .is_some_and(|index| !layout.has_button(index));
        let pressed_button_removed = self
            .pressed_button()
            .is_some_and(|index| !layout.has_button(index));
        if let Ok(mut current) = self.state.layout.lock() {
            *current = layout;
        }
        redraw_hover(hwnd, &self.state, hovered);
        if hovered_button_removed && over_window {
            unsafe {
                SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
            }
        }
        if pressed_button_removed {
            self.state.pressed.store(0, Ordering::Relaxed);
            unsafe {
                if GetCapture() == hwnd {
                    ReleaseCapture();
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
    }
    pub fn set_fullscreen(&self, fullscreen: bool) {
        if let Ok(mut layout) = self.state.layout.lock() {
            layout.fullscreen = fullscreen;
        }
        self.state.pressed.store(0, Ordering::Relaxed);
        self.state.hovered.store(0, Ordering::Relaxed);
        apply_dwm_frame(
            self.hwnd as HWND,
            fullscreen || self.state.maximized.load(Ordering::Relaxed),
            self.state.custom_frame,
        );
        unsafe {
            ReleaseCapture();
            SetWindowPos(
                self.hwnd as HWND,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    pub fn header_hovered(&self) -> bool {
        self.state.header_hovered.load(Ordering::Relaxed)
    }
    pub fn hovered_button(&self) -> Option<usize> {
        button_index(self.state.hovered.load(Ordering::Relaxed))
    }
    pub fn pressed_button(&self) -> Option<usize> {
        button_index(self.state.pressed.load(Ordering::Relaxed))
    }
}

fn apply_dwm_frame(hwnd: HWND, flush: bool, custom_frame: bool) {
    // Extending a native frame under a clipped Win10 window leaves white
    // horizontal slivers outside its four corners.
    let flush = flush || custom_frame;
    // Winit's client-drawn window can disable non-client rendering. Extending
    // the frame alone cannot restore a shadow while that policy is disabled.
    let policy = if flush {
        DWMNCRP_DISABLED
    } else {
        DWMNCRP_ENABLED
    };
    // The empty non-client area from WM_NCCALCSIZE can prevent DWM's automatic
    // rounding heuristic. Opt the whole HWND in, including the two bottom corners.
    // A maximized frame ends exactly at the work area. As with borderless
    // fullscreen, keep its corners square and its border off the content.
    let preference = if flush {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    // A single composited edge keeps the native border/shadow after we remove
    // the system caption. This extends into existing client pixels: it does not
    // reserve space or move the shelf/reader.
    let margins = MARGINS {
        cyBottomHeight: i32::from(!flush),
        ..Default::default()
    };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY as u32,
            (&policy as *const i32).cast(),
            std::mem::size_of_val(&policy) as u32,
        );
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        if custom_frame {
            return;
        }
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&preference as *const i32).cast(),
            std::mem::size_of_val(&preference) as u32,
        );
    }
}

fn button_index(hit: u32) -> Option<usize> {
    [HTMINBUTTON, HTMAXBUTTON, HTCLOSE]
        .iter()
        .position(|code| *code == hit)
}

fn contains(rect: [i32; 4], point: POINT) -> bool {
    point.x >= rect[0] && point.x < rect[2] && point.y >= rect[1] && point.y < rect[3]
}
fn hit(
    layout: &FrameLayout,
    point: POINT,
    width: i32,
    height: i32,
    border: i32,
    maximized: bool,
) -> u32 {
    if layout.fullscreen {
        return HTCLIENT;
    }
    if !maximized {
        let left = point.x < border;
        let right = point.x >= width - border;
        let top = point.y < border;
        let bottom = point.y >= height - border;
        match (left, right, top, bottom) {
            (true, _, true, _) => return HTTOPLEFT,
            (_, true, true, _) => return HTTOPRIGHT,
            (true, _, _, true) => return HTBOTTOMLEFT,
            (_, true, _, true) => return HTBOTTOMRIGHT,
            (true, _, _, _) => return HTLEFT,
            (_, true, _, _) => return HTRIGHT,
            (_, _, true, _) => return HTTOP,
            (_, _, _, true) => return HTBOTTOM,
            _ => {}
        }
    }
    if let Some(index) = layout
        .buttons
        .iter()
        .position(|rect| rect.is_some_and(|rect| contains(rect, point)))
    {
        return [HTMINBUTTON, HTMAXBUTTON, HTCLOSE][index];
    }
    if layout.drag_enabled
        && layout.header.is_some_and(|rect| contains(rect, point))
        && !layout.excluded.iter().any(|rect| contains(*rect, point))
    {
        return HTCAPTION;
    }
    HTCLIENT
}

fn redraw_hover(hwnd: HWND, state: &State, hovered: u32) {
    if state.hovered.swap(hovered, Ordering::Relaxed) != hovered {
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

fn monitor_info(hwnd: HWND) -> Option<MONITORINFO> {
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let handle = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    (unsafe { GetMonitorInfoW(handle, &mut monitor) } != 0).then_some(monitor)
}

fn rect_edges(rect: RECT) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

// Windows 11 can expand an exact work-area placement by the resize border
// *after* WM_WINDOWPOSCHANGING, even with custom WM_GETMINMAXINFO. Suppress
// that adjustment only until Windows has computed the outer rectangle. Keep
// WS_THICKFRAME throughout and restore the caption for dragging and Snap.
fn prepare_maximized_frame(hwnd: HWND, state: &State, pos: &mut WINDOWPOS) {
    if pos.flags & (SWP_NOSIZE | SWP_NOMOVE) != 0 || unsafe { IsZoomed(hwnd) } == 0 {
        return;
    }
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    if style & WS_CAPTION == WS_CAPTION
        && unsafe { SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_BORDER) as i32) } != 0
    {
        state.restore_border.store(true, Ordering::Relaxed);
        pos.flags |= SWP_FRAMECHANGED;
    }
}

fn restore_maximized_frame(hwnd: HWND, state: &State) {
    if state.restore_border.swap(false, Ordering::Relaxed) {
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(hwnd, GWL_STYLE, (style | WS_BORDER) as i32);
        }
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    pointer: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        unsafe {
            RemoveWindowSubclass(hwnd, Some(procedure), SUBCLASS_ID);
            drop(Box::from_raw(pointer as *mut Subclass));
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    let subclass = unsafe { &*(pointer as *const Subclass) };
    let state = &subclass.state;
    let layout = state
        .layout
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    // The graphics surface is initialized while the HWND is hidden and can
    // change DWM policy. Reapply when exposing it, as well as after composition
    // changes, without doing this work on every redraw or resize.
    let zoom_changed =
        if message == WM_SIZE && matches!(wparam as u32, SIZE_MAXIMIZED | SIZE_RESTORED) {
            let maximized = wparam as u32 == SIZE_MAXIMIZED;
            state.maximized.swap(maximized, Ordering::Relaxed) != maximized
        } else {
            false
        };
    if zoom_changed
        || message == WM_DWMCOMPOSITIONCHANGED
        || (message == WM_SHOWWINDOW && wparam != 0)
    {
        apply_dwm_frame(
            hwnd,
            layout.fullscreen || state.maximized.load(Ordering::Relaxed),
            state.custom_frame,
        );
    }
    if message == WM_WINDOWPOSCHANGING && !layout.fullscreen {
        let state = Arc::clone(state);
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        prepare_maximized_frame(hwnd, &state, unsafe { &mut *(lparam as *mut WINDOWPOS) });
        return result;
    }
    if matches!(message, WM_NCCALCSIZE | WM_WINDOWPOSCHANGED) {
        restore_maximized_frame(hwnd, state);
    }
    // Forward activation for winit's focus tracking without letting Windows
    // paint a classic title bar over our caption.
    let lparam = if message == WM_NCACTIVATE { -1 } else { lparam };
    if matches!(
        message,
        WM_WINDOWPOSCHANGED
            | WM_NCACTIVATE
            | WM_DPICHANGED
            | WM_SETTINGCHANGE
            | WM_DISPLAYCHANGE
            | WM_DWMCOMPOSITIONCHANGED
    ) && let Some(shadow) = &subclass.shadow
    {
        let shadow = Rc::clone(shadow);
        // SetWindowRgn synchronously sends another WM_WINDOWPOSCHANGED.
        // Skip the nested update, but always let winit handle its messages.
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        if unsafe { IsWindow(hwnd) } != 0
            && let Ok(mut shadow) = shadow.try_borrow_mut()
        {
            shadow.sync(hwnd, layout.fullscreen, message, wparam);
        }
        return result;
    }
    if message == WM_GETMINMAXINFO && !layout.fullscreen {
        // Let winit apply its tracking constraints first. When minimized,
        // taskbar Peek positions the saved surface by the outer bounds. An
        // invisible resize border would shift the preview by its thickness.
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        if let Some(monitor) = monitor_info(hwnd)
            && let Some([x, y, width, height]) =
                crate::maximize::bounds(rect_edges(monitor.rcMonitor), rect_edges(monitor.rcWork))
        {
            let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            info.ptMaxPosition = POINT { x, y };
            info.ptMaxSize = POINT {
                x: width,
                y: height,
            };
        }
        return result;
    }
    if message == WM_NCCALCSIZE {
        if wparam != 0
            && !layout.fullscreen
            && unsafe { IsZoomed(hwnd) } != 0
            && let Some(monitor) = monitor_info(hwnd)
        {
            // Also cover a maximized placement restored by the shell with
            // legacy overhanging borders. Never enlarge a transitional rect.
            let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
            let outer = params.rgrc[0];
            let work = monitor.rcWork;
            if outer.left <= work.left
                && outer.top <= work.top
                && outer.right >= work.right
                && outer.bottom >= work.bottom
            {
                params.rgrc[0] = work;
            }
        }
        return 0;
    }
    if message == WM_NCHITTEST {
        let mut point = POINT {
            x: (lparam as u32 & 0xffff) as i16 as i32,
            y: ((lparam as u32 >> 16) & 0xffff) as i16 as i32,
        };
        let mut rect = RECT::default();
        unsafe {
            ScreenToClient(hwnd, &mut point);
            GetClientRect(hwnd, &mut rect);
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let border = unsafe {
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        }
        .max(4);
        return hit(
            &layout,
            point,
            rect.right,
            rect.bottom,
            border,
            unsafe { IsZoomed(hwnd) } != 0,
        ) as LRESULT;
    }
    if message == WM_SETCURSOR
        && let Some(index) = button_index((lparam as u32) & 0xffff)
    {
        // Winit applies the egui cursor only to HTCLIENT. Caption hit codes
        // let the shell recognize the maximize button for Snap Layouts.
        let cursor = if layout.has_button(index) {
            IDC_HAND
        } else {
            IDC_ARROW
        };
        unsafe {
            SetCursor(LoadCursorW(std::ptr::null_mut(), cursor));
        }
        return 1;
    }
    if matches!(message, WM_MOUSEMOVE | WM_NCMOUSEMOVE) {
        let mut point = POINT {
            x: (lparam as u32 & 0xffff) as i16 as i32,
            y: ((lparam as u32 >> 16) & 0xffff) as i16 as i32,
        };
        if message == WM_NCMOUSEMOVE {
            unsafe {
                ScreenToClient(hwnd, &mut point);
            }
        }
        let hovered = layout.header.is_some_and(|rect| contains(rect, point));
        if state.header_hovered.swap(hovered, Ordering::Relaxed) != hovered {
            unsafe {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        if message == WM_MOUSEMOVE {
            redraw_hover(hwnd, state, 0);
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                TrackMouseEvent(&mut track);
            }
        }
    }
    if matches!(message, WM_MOUSELEAVE | WM_NCMOUSELEAVE)
        && state.header_hovered.swap(false, Ordering::Relaxed)
    {
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
    if message == WM_NCMOUSEMOVE {
        redraw_hover(
            hwnd,
            state,
            if button_index(wparam as u32).is_some_and(|index| layout.has_button(index)) {
                wparam as u32
            } else {
                0
            },
        );
        let mut track = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | TME_NONCLIENT,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        unsafe {
            TrackMouseEvent(&mut track);
        }
        // Default non-client hover painting can flash a classic Windows
        // caption button over our client-drawn button.
        if button_index(wparam as u32).is_some() {
            return 0;
        }
    }
    if message == WM_NCMOUSELEAVE {
        redraw_hover(hwnd, state, 0);
        return 0;
    }
    if message == WM_NCLBUTTONUP && button_index(wparam as u32).is_some() {
        return 0;
    }
    if matches!(message, WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK)
        && let Some(index) = button_index(wparam as u32)
    {
        if layout.has_button(index) {
            state.pressed.store(wparam as u32, Ordering::Relaxed);
            unsafe {
                SetCapture(hwnd);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        return 0;
    }
    let pressed = state.pressed.load(Ordering::Relaxed);
    if pressed != 0 && matches!(message, WM_MOUSEMOVE | WM_LBUTTONUP) {
        let point = POINT {
            x: (lparam as u32 & 0xffff) as i16 as i32,
            y: ((lparam as u32 >> 16) & 0xffff) as i16 as i32,
        };
        let hovered = button_index(pressed)
            .is_some_and(|index| layout.buttons[index].is_some_and(|rect| contains(rect, point)));
        redraw_hover(hwnd, state, if hovered { pressed } else { 0 });
        if message == WM_LBUTTONUP {
            state.pressed.store(0, Ordering::Relaxed);
            unsafe {
                ReleaseCapture();
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            if hovered && !layout.fullscreen {
                let command = match pressed {
                    HTMINBUTTON => SC_MINIMIZE,
                    HTCLOSE => SC_CLOSE,
                    _ if unsafe { IsZoomed(hwnd) } != 0 => SC_RESTORE,
                    _ => SC_MAXIMIZE,
                };
                unsafe {
                    PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0);
                }
            }
        }
        return 0;
    }
    if message == WM_CAPTURECHANGED && state.pressed.swap(0, Ordering::Relaxed) != 0 {
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
    if message == WM_NCPAINT {
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_NCRENDERING_ENABLED, DwmGetWindowAttribute};

    fn non_client_rendering(hwnd: HWND) -> Option<bool> {
        let mut enabled = 0_i32;
        let result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_ENABLED as u32,
                (&mut enabled as *mut i32).cast(),
                std::mem::size_of_val(&enabled) as u32,
            )
        };
        (result >= 0).then_some(enabled != 0)
    }

    fn corner_preference(hwnd: HWND) -> Option<i32> {
        let mut preference = -1_i32;
        let result = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&mut preference as *mut i32).cast(),
                std::mem::size_of_val(&preference) as u32,
            )
        };
        (result >= 0).then_some(preference)
    }
    struct HiddenWindow(HWND);
    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
    fn hidden_window() -> HiddenWindow {
        let class = [83u16, 84, 65, 84, 73, 67, 0]; // Built-in STATIC class.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                800,
                600,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        HiddenWindow(hwnd)
    }

    #[test]
    fn maximized_preview_and_client_share_the_final_work_area() {
        let window = hidden_window();
        let hwnd = window.0;
        let _frame = WindowFrame::install(hwnd as isize).unwrap();
        let monitor = monitor_info(hwnd).unwrap();
        let work = monitor.rcWork;
        let mut limits = MINMAXINFO::default();
        unsafe {
            SendMessageW(
                hwnd,
                WM_GETMINMAXINFO,
                0,
                (&mut limits as *mut MINMAXINFO) as LPARAM,
            );
        }
        assert_eq!(limits.ptMaxPosition.x + monitor.rcMonitor.left, work.left);
        assert_eq!(limits.ptMaxPosition.y + monitor.rcMonitor.top, work.top);
        assert_eq!(limits.ptMaxSize.x, work.right - work.left);
        assert_eq!(limits.ptMaxSize.y, work.bottom - work.top);

        // Exercise actual positioning without showing the test window. On
        // Windows 11 the final rect can differ from the requested max size.
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 | WS_MAXIMIZE;
        let mut outer = RECT::default();
        let mut client = RECT::default();
        unsafe {
            SetWindowLongW(hwnd, GWL_STYLE, style as i32);
            assert_ne!(
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    work.left,
                    work.top,
                    limits.ptMaxSize.x,
                    limits.ptMaxSize.y,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
                ),
                0
            );
            assert_ne!(GetWindowRect(hwnd, &mut outer), 0);
            assert_ne!(GetClientRect(hwnd, &mut client), 0);
            assert_eq!(GetWindowLongW(hwnd, GWL_STYLE) as u32, style);
        }
        assert_eq!(rect_edges(outer), rect_edges(work));
        assert_eq!(client.right, limits.ptMaxSize.x);
        assert_eq!(client.bottom, limits.ptMaxSize.y);
    }

    #[test]
    fn custom_frame_removes_caption_and_restores_saved_bounds_on_a_real_hidden_window() {
        let window = hidden_window();
        let hwnd = window.0;
        let frame = WindowFrame::install(hwnd as isize).unwrap();
        let supports_dwm = non_client_rendering(hwnd).is_some();
        if supports_dwm {
            assert_eq!(non_client_rendering(hwnd), Some(!frame.state.custom_frame));
        }
        let supports_corners = corner_preference(hwnd).is_some();
        if supports_corners {
            assert_eq!(corner_preference(hwnd), Some(DWMWCP_ROUND));
        }
        let mut client = RECT::default();
        let mut outer = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut client);
            GetWindowRect(hwnd, &mut outer);
        }
        assert_eq!(
            client.right,
            outer.right - outer.left,
            "no system title bar or border consumes the client area"
        );
        assert_eq!(client.bottom, outer.bottom - outer.top);
        assert_ne!(
            unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_THICKFRAME,
            0
        );
        let mut placement = frame.save_placement().unwrap();
        placement.0.showCmd = SW_HIDE as u32; // Keep this integration test invisible.
        frame.set_fullscreen(true);
        if supports_dwm {
            assert_eq!(non_client_rendering(hwnd), Some(false));
        }
        if supports_corners {
            assert_eq!(corner_preference(hwnd), Some(DWMWCP_DONOTROUND));
        }
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                120,
                160,
                1100,
                750,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        frame.set_fullscreen(false);
        if supports_dwm {
            assert_eq!(non_client_rendering(hwnd), Some(!frame.state.custom_frame));
        }
        if supports_corners {
            assert_eq!(corner_preference(hwnd), Some(DWMWCP_ROUND));
        }
        frame.restore_placement(&placement);
        let restored = frame.save_placement().unwrap();
        let expected = placement.0.rcNormalPosition;
        let actual = restored.0.rcNormalPosition;
        assert_eq!(
            [actual.left, actual.top, actual.right, actual.bottom],
            [expected.left, expected.top, expected.right, expected.bottom]
        );
    }

    #[test]
    fn native_caption_buttons_request_system_actions_and_cancel_outside_releases() {
        let class = [83u16, 84, 65, 84, 73, 67, 0];
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                800,
                600,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let _window = HiddenWindow(hwnd);
        let frame = WindowFrame::install(hwnd as isize).unwrap();
        frame.set_layout(FrameLayout {
            header: Some([0, 0, 800, 44]),
            buttons: [
                Some([662, 0, 708, 44]),
                Some([708, 0, 754, 44]),
                Some([754, 0, 800, 44]),
            ],
            drag_enabled: true,
            ..Default::default()
        });
        for (index, (hit, command)) in [
            (HTMINBUTTON, SC_MINIMIZE),
            (HTMAXBUTTON, SC_MAXIMIZE),
            (HTCLOSE, SC_CLOSE),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 685 + index * 46;
            unsafe {
                assert_eq!(
                    SendMessageW(hwnd, WM_SETCURSOR, hwnd as usize, hit as LPARAM),
                    1
                );
                SendMessageW(hwnd, WM_NCMOUSEMOVE, hit as usize, 0);
            }
            assert_eq!(frame.hovered_button(), Some(index));
            unsafe {
                SendMessageW(hwnd, WM_NCMOUSELEAVE, 0, 0);
            }
            assert_eq!(frame.hovered_button(), None);
            unsafe {
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, hit as usize, 0);
            }
            assert_eq!(frame.pressed_button(), Some(index));
            unsafe {
                SendMessageW(hwnd, WM_LBUTTONUP, 0, ((22 << 16) | x) as isize);
            }
            assert_eq!(frame.pressed_button(), None);
            let mut message = MSG::default();
            assert_ne!(
                unsafe {
                    PeekMessageW(&mut message, hwnd, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE)
                },
                0
            );
            assert_eq!(message.wParam, command as usize);
            // Consume rather than dispatch: this test never shows/minimizes/closes a visible window.
        }
        unsafe {
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCLOSE as usize, 0);
            SendMessageW(hwnd, WM_LBUTTONUP, 0, (100 << 16) | 500);
        }
        assert_eq!(frame.pressed_button(), None);
        let mut message = MSG::default();
        assert_eq!(
            unsafe { PeekMessageW(&mut message, hwnd, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE) },
            0
        );

        unsafe {
            SendMessageW(hwnd, WM_NCMOUSEMOVE, HTCLOSE as usize, 0);
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCLOSE as usize, 0);
        }
        assert_eq!(frame.pressed_button(), Some(2));
        frame.set_layout(FrameLayout {
            header: Some([0, 0, 800, 44]),
            ..Default::default()
        });
        assert_eq!(frame.hovered_button(), None);
        assert_eq!(frame.pressed_button(), None);
        assert_ne!(unsafe { GetCapture() }, hwnd);
        unsafe {
            SendMessageW(hwnd, WM_NCMOUSEMOVE, HTCLOSE as usize, 0);
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCLOSE as usize, 0);
            SendMessageW(hwnd, WM_LBUTTONUP, 0, (22 << 16) | 777);
        }
        assert_eq!(frame.hovered_button(), None);
        assert_eq!(frame.pressed_button(), None);
        assert_eq!(
            unsafe { PeekMessageW(&mut message, hwnd, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE) },
            0
        );
    }
    #[test]
    fn native_hit_testing_keeps_controls_out_of_drag_and_fullscreen_out_of_resize() {
        let mut layout = FrameLayout {
            header: Some([0, 0, 1000, 44]),
            excluded: vec![[0, 0, 110, 44], [862, 0, 1000, 44]],
            buttons: [
                Some([862, 0, 908, 44]),
                Some([908, 0, 954, 44]),
                Some([954, 0, 1000, 44]),
            ],
            drag_enabled: true,
            ..Default::default()
        };
        let test = |layout: &FrameLayout, x, y, maximized| {
            hit(layout, POINT { x, y }, 1000, 700, 8, maximized)
        };
        assert_eq!(test(&layout, 500, 22, false), HTCAPTION);
        assert_eq!(test(&layout, 50, 22, false), HTCLIENT);
        assert_eq!(test(&layout, 930, 22, false), HTMAXBUTTON);
        assert_eq!(test(&layout, 977, 22, false), HTCLOSE);
        assert_eq!(test(&layout, 877, 22, false), HTMINBUTTON);
        assert_eq!(test(&layout, 1, 1, false), HTTOPLEFT);
        assert_eq!(test(&layout, 999, 699, false), HTBOTTOMRIGHT);
        assert_eq!(test(&layout, 500, 1, true), HTCAPTION);
        let covered = FrameLayout {
            buttons: [None; 3],
            drag_enabled: false,
            ..layout.clone()
        };
        for x in [877, 930, 977] {
            assert_eq!(test(&covered, x, 22, false), HTCLIENT);
        }
        assert_eq!(test(&covered, 500, 22, false), HTCLIENT);
        assert_eq!(test(&covered, 1, 1, false), HTTOPLEFT);
        layout.fullscreen = true;
        assert_eq!(test(&layout, 930, 22, false), HTCLIENT);
        assert_eq!(test(&layout, 1, 1, false), HTCLIENT);
    }
}
