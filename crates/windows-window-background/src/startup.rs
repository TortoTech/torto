//! Minimal process and dialog APIs for the short-lived startup observer.
use std::{io, os::windows::io::AsRawHandle, process::Child, ptr};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, GetProcessId, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
    UI::Controls::{
        TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_ERROR_ICON,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_SIZE_TO_CONTENT, TaskDialogIndirect,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashAction {
    Retry,
    Copy,
    Report,
    Close,
}

pub fn crash_dialog(description: &str, allow_retry: bool) -> io::Result<CrashAction> {
    use windows_sys::w;
    let content: Vec<u16> = description.encode_utf16().chain(Some(0)).collect();
    let actions = [
        TASKDIALOG_BUTTON {
            nButtonID: 101,
            pszButtonText: w!("使用 DX12 重试"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 102,
            pszButtonText: w!("复制诊断信息"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 103,
            pszButtonText: w!("上报问题"),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 104,
            pszButtonText: w!("关闭"),
        },
    ];
    let buttons = &actions[usize::from(!allow_retry)..];
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: w!("Torto"),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_ERROR_ICON,
        },
        pszMainInstruction: w!("Torto 启动时意外退出"),
        pszContent: content.as_ptr(),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 104,
        ..Default::default()
    };
    let mut choice = 0;
    // SAFETY: all UTF-16 strings, the button array and output remain valid for
    // this synchronous call. The executable includes the common controls v6 manifest.
    let result =
        unsafe { TaskDialogIndirect(&config, &mut choice, ptr::null_mut(), ptr::null_mut()) };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    Ok(match choice {
        101 if allow_retry => CrashAction::Retry,
        102 => CrashAction::Copy,
        103 => CrashAction::Report,
        _ => CrashAction::Close,
    })
}
