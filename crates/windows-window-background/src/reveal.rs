use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr};

use windows_sys::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName},
};

pub fn reveal_in_explorer(path: &Path) -> io::Result<()> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut item = ptr::null_mut();
    // SAFETY: Stay on this worker thread for the entire COM operation. Reuse an
    // existing apartment if incompatible, and balance both S_OK and S_FALSE.
    unsafe {
        let init = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if init < 0 && init != RPC_E_CHANGED_MODE {
            return Err(io::Error::from_raw_os_error(init));
        }
        let mut hr = SHParseDisplayName(
            wide.as_ptr(),
            ptr::null_mut(),
            &mut item,
            0,
            ptr::null_mut(),
        );
        if hr >= 0 {
            // A zero item count means the full PIDL identifies one file to select.
            hr = SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0);
            CoTaskMemFree(item.cast());
        }
        if init >= 0 {
            CoUninitialize();
        }
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
    }
    Ok(())
}
