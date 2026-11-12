//! Registry reads and the session id, for `probes`.

use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_ANY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use super::util::wide;

pub(crate) fn session_id() -> Option<u32> {
    let mut session = 0u32;
    // SAFETY: `session` is a valid, writable u32 for the duration of the call.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    (ok != 0).then_some(session)
}

fn os_message(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

pub(crate) fn hklm_dword(key: &str, value: &str) -> Result<Option<u32>, String> {
    let key = wide(key);
    let value = wide(value);
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the key and value names are NUL-terminated UTF-16 buffers that outlive the call; `data`
    // has room for the `size` bytes the call may write; the type pointer may be null.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(Some(data)),
        ERROR_FILE_NOT_FOUND => Ok(None),
        code => Err(os_message(code)),
    }
}

pub(crate) fn hklm_value_exists(key: &str, value: &str) -> Result<bool, String> {
    let key = wide(key);
    let value = wide(value);
    let mut size = 0u32;
    // SAFETY: the names are NUL-terminated UTF-16 buffers that outlive the call; with a null data
    // pointer the call only reports the value's size into `size`.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_ANY,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        code => Err(os_message(code)),
    }
}
