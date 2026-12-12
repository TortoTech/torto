//! Minimal process APIs for the short-lived startup observer.
use std::{io, os::windows::io::AsRawHandle, process::Child, ptr};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, GetProcessId, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
};

/// Only this child can use the returned handle. Holding a reference before the
/// GPU starts also works when the parent dies before the child is scheduled.
pub fn duplicate_for_observer(child: &Child) -> io::Result<usize> {
    let mut remote = ptr::null_mut();
    // SAFETY: the Child owns a live process handle; the non-inheritable copy
    // grants only wait/query rights and resides in the child's handle table.
    let ok = unsafe {
        let current = GetCurrentProcess();
        DuplicateHandle(
            current,
            current,
            child.as_raw_handle(),
            &mut remote,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            0,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(remote as usize)
}

/// Called only in the observer. Never claim ownership of a handle supplied
/// over IPC. Windows reclaims the duplicate when the observer exits.
pub fn observed_exit_code(handle: usize, pid: u32, timeout_ms: u32) -> Option<u32> {
    let process = handle as HANDLE;
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let mut code = 0;
    // SAFETY: these Win32 calls validate the handle in the kernel. GetProcessId
    // checks its type and identity before waiting. No raw pointer is dereferenced.
    unsafe {
        if GetProcessId(process) != pid
            || WaitForSingleObject(process, timeout_ms) != WAIT_OBJECT_0
            || GetExitCodeProcess(process, &mut code) == 0
        {
            return None;
        }
    }
    Some(code)
}
