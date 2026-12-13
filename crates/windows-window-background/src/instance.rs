//! Windows single-instance helpers: directory identity key, overlapped Named Pipe IPC
//! with end-to-end deadlines, and foreground window restoration.

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT, WaitNamedPipeW,
    };
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FlashWindow, IsIconic, SW_RESTORE, SetForegroundWindow,
        ShowWindow,
    };

    const MAX_MESSAGE_BYTES: usize = 64 * 1024;
    const SERVER_IO_TIMEOUT: Duration = Duration::from_millis(500);

    fn wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    struct EventGuard(HANDLE);
    impl EventGuard {
        fn new() -> io::Result<Self> {
            let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
    }
    impl Drop for EventGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Returns a stable volume + file-index identifier for an existing directory,
    /// unifying junctions, 8.3 short paths, and drive aliases pointing to the
    /// same directory.
    pub fn directory_identity_key(path: &Path) -> Option<String> {
        let wide = wide_null(path.as_os_str());
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return None;
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        Some(format!(
            "vol:{:08x}-id:{:08x}{:08x}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        ))
    }

    /// Grants the existing desktop instance permission to bring its window to the
    /// foreground.
    pub fn allow_set_foreground_window(pid: u32) {
        if pid != 0 {
            unsafe {
                AllowSetForegroundWindow(pid);
            }
        }
    }

    /// Restores a minimized window and attempts to bring it to the foreground,
    /// flashing the taskbar button if Windows denies foreground focus.
    pub fn restore_and_focus_window(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let hwnd = hwnd as HWND;
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            if SetForegroundWindow(hwnd) == 0 {
                FlashWindow(hwnd, 1);
            }
        }
    }

    fn cancel_and_drain(handle: HANDLE, overlapped: &mut OVERLAPPED) {
        unsafe {
            CancelIoEx(handle, overlapped);
            let mut transferred: u32 = 0;
            // Wait until the kernel finishes cancelling the overlapped I/O so
            // stack-allocated OVERLAPPED, buffers, and event handles are never
            // freed while still referenced by the kernel.
            GetOverlappedResult(handle, overlapped, &mut transferred, 1);
        }
    }

    fn wait_overlapped(
        handle: HANDLE,
        overlapped: &mut OVERLAPPED,
        event: HANDLE,
        deadline: Instant,
        stop: Option<&AtomicBool>,
    ) -> io::Result<u32> {
        loop {
            if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                cancel_and_drain(handle, overlapped);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "IPC cancelled"));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                cancel_and_drain(handle, overlapped);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "IPC timed out"));
            }
            let slice_ms = if stop.is_some() {
                remaining.as_millis().min(50) as u32
            } else {
                remaining.as_millis().min(u32::MAX as u128) as u32
            };
            let wait = unsafe { WaitForSingleObject(event, slice_ms.max(1)) };
            if wait == WAIT_OBJECT_0 {
                let mut transferred: u32 = 0;
                let ok = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 0) };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_BROKEN_PIPE || err == ERROR_NO_DATA {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "IPC pipe closed",
                        ));
                    }
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                return Ok(transferred);
            }
            if wait != WAIT_TIMEOUT {
                cancel_and_drain(handle, overlapped);
                return Err(io::Error::last_os_error());
            }
        }
    }

    fn write_all_overlapped(
        handle: HANDLE,
        mut buf: &[u8],
        deadline: Instant,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        let event = EventGuard::new()?;
        while !buf.is_empty() {
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.0;
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    handle,
                    buf.as_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut written,
                    &mut overlapped,
                )
            };
            let n = if ok != 0 {
                written
            } else {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                wait_overlapped(handle, &mut overlapped, event.0, deadline, stop)?
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "IPC pipe wrote zero bytes",
                ));
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }

    fn read_exact_overlapped(
        handle: HANDLE,
        mut buf: &mut [u8],
        deadline: Instant,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        let event = EventGuard::new()?;
        while !buf.is_empty() {
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.0;
            let mut read: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    handle,
                    buf.as_mut_ptr(),
                    buf.len().min(u32::MAX as usize) as u32,
                    &mut read,
                    &mut overlapped,
                )
            };
            let n = if ok != 0 {
                read
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE || err == ERROR_NO_DATA {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "IPC pipe closed",
                    ));
                }
                if err != ERROR_IO_PENDING {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                wait_overlapped(handle, &mut overlapped, event.0, deadline, stop)?
            };
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IPC pipe EOF"));
            }
            buf = &mut buf[n as usize..];
        }
        Ok(())
    }

    fn write_frame(
        handle: HANDLE,
        payload: &[u8],
        deadline: Instant,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        if payload.len() > MAX_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPC payload too large",
            ));
        }
        let len = (payload.len() as u32).to_le_bytes();
        write_all_overlapped(handle, &len, deadline, stop)?;
        write_all_overlapped(handle, payload, deadline, stop)?;
        Ok(())
    }

    fn read_frame(
        handle: HANDLE,
        deadline: Instant,
        stop: Option<&AtomicBool>,
    ) -> io::Result<Vec<u8>> {
        let mut len_buf = [0u8; 4];
        read_exact_overlapped(handle, &mut len_buf, deadline, stop)?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > MAX_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC frame exceeds limit",
            ));
        }
        let mut payload = vec![0u8; len];
        read_exact_overlapped(handle, &mut payload, deadline, stop)?;
        Ok(payload)
    }

    /// Sends a single framed request to a local Named Pipe server with a single
    /// end-to-end deadline covering connect, write, and read. Grants foreground
    /// permission to the verified pipe server PID before sending the payload.
    pub fn send_pipe_request(
        pipe_name: &str,
        payload: &[u8],
        timeout: Duration,
    ) -> io::Result<Vec<u8>> {
        let wide = wide_null(OsStr::new(pipe_name));
        let deadline = Instant::now() + timeout;
        let handle = loop {
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                break handle;
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_BUSY {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "IPC pipe busy"));
                }
                let wait_ms = remaining.as_millis().min(100) as u32;
                unsafe {
                    WaitNamedPipeW(wide.as_ptr(), wait_ms.max(1));
                }
                continue;
            }
            if err == ERROR_FILE_NOT_FOUND {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "IPC pipe not found",
                ));
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        };

        // Grant foreground activation permission to the actual pipe server PID
        // before sending the request so SetForegroundWindow succeeds immediately.
        let mut server_pid: u32 = 0;
        if unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid) } != 0 {
            allow_set_foreground_window(server_pid);
        }

        let result = (|| {
            write_frame(handle, payload, deadline, None)?;
            read_frame(handle, deadline, None)
        })();
        unsafe {
            CloseHandle(handle);
        }
        result
    }

    /// Runs an overlapped Named Pipe server loop until `stop` is set to true.
    /// Every connect, read, and write is cancellable on `stop` and bounded by a
    /// short per-client deadline so shutdown never blocks.
    pub fn serve_pipe(
        pipe_name: &str,
        stop: Arc<AtomicBool>,
        handler: impl Fn(&[u8]) -> Vec<u8>,
    ) {
        let wide = wide_null(OsStr::new(pipe_name));
        let Ok(connect_event) = EventGuard::new() else {
            return;
        };
        while !stop.load(Ordering::Acquire) {
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE
                        | PIPE_READMODE_BYTE
                        | PIPE_WAIT
                        | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    MAX_MESSAGE_BYTES as u32,
                    MAX_MESSAGE_BYTES as u32,
                    0,
                    ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }

            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = connect_event.0;
            let connected = unsafe { ConnectNamedPipe(handle, &mut overlapped) };
            let client_ready = if connected != 0 {
                true
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    true
                } else if err == ERROR_IO_PENDING {
                    loop {
                        if stop.load(Ordering::Acquire) {
                            cancel_and_drain(handle, &mut overlapped);
                            break false;
                        }
                        let wait = unsafe { WaitForSingleObject(connect_event.0, 50) };
                        if wait == WAIT_OBJECT_0 {
                            let mut transferred: u32 = 0;
                            break unsafe {
                                GetOverlappedResult(handle, &overlapped, &mut transferred, 0) != 0
                            };
                        }
                        if wait != WAIT_TIMEOUT {
                            cancel_and_drain(handle, &mut overlapped);
                            break false;
                        }
                    }
                } else {
                    false
                }
            };

            if client_ready && !stop.load(Ordering::Acquire) {
                let deadline = Instant::now() + SERVER_IO_TIMEOUT;
                if let Ok(request) = read_frame(handle, deadline, Some(&stop)) {
                    let response = handler(&request);
                    if write_frame(handle, &response, deadline, Some(&stop)).is_ok() {
                        // Wait briefly for the client to read the ACK and close
                        // its end before disconnecting so unread ACK bytes are
                        // not discarded by DisconnectNamedPipe.
                        let mut eof = [0u8; 1];
                        let _ = read_exact_overlapped(handle, &mut eof, deadline, Some(&stop));
                    }
                }
            }
            unsafe {
                DisconnectNamedPipe(handle);
                CloseHandle(handle);
            }
        }
    }

    /// Wakes a waiting `serve_pipe` loop by opening a dummy connection after
    /// `stop` has been set.
    pub fn wake_pipe_for_shutdown(pipe_name: &str) {
        let wide = wide_null(OsStr::new(pipe_name));
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            unsafe {
                CloseHandle(handle);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use imp::{
    allow_set_foreground_window, directory_identity_key, restore_and_focus_window,
    send_pipe_request, serve_pipe, wake_pipe_for_shutdown,
};
