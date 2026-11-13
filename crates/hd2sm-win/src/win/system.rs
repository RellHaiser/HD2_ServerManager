//! Registry reads and the session id, for `probes`; registry writes and the firewall rules' key, for
//! `setup`.

use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_ANY, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegGetValueW,
    RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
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

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key came from RegOpenKeyExW or RegCreateKeyExW and is closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

/// Sets a `REG_DWORD` under `HKEY_LOCAL_MACHINE`, making the key if needed. Needs an administrator.
pub(crate) fn hklm_set_dword(key: &str, value: &str, data: u32) -> Result<(), String> {
    let key = wide(key);
    let value = wide(value);
    let mut handle: HKEY = ptr::null_mut();
    // SAFETY: the key name is NUL-terminated and outlives the call; `handle` receives a key that `Key`
    // closes; no class, security attributes or disposition.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut handle,
            ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(os_message(status));
    }
    let handle = Key(handle);
    let bytes = data.to_le_bytes();
    // SAFETY: the value name is NUL-terminated; `bytes` holds the 4 bytes passed.
    let status = unsafe {
        RegSetValueExW(
            handle.0,
            value.as_ptr(),
            0,
            REG_DWORD,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(os_message(status));
    }
    Ok(())
}

/// The `REG_SZ` values of a key under `HKEY_LOCAL_MACHINE`, by name.
pub(crate) fn hklm_strings(key: &str) -> Result<Vec<(String, String)>, String> {
    let name = wide(key);
    let mut handle: HKEY = ptr::null_mut();
    // SAFETY: the key name is NUL-terminated; `handle` receives a key that `Key` closes.
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, name.as_ptr(), 0, KEY_READ, &mut handle) };
    if status != ERROR_SUCCESS {
        return Err(os_message(status));
    }
    let handle = Key(handle);
    let (mut longest_name, mut longest_data) = (0u32, 0u32);
    // SAFETY: only the two lengths are asked for; every other out parameter is null.
    let status = unsafe {
        RegQueryInfoKeyW(
            handle.0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut longest_name,
            &mut longest_data,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(os_message(status));
    }
    let mut names = vec![0u16; longest_name as usize + 1];
    let mut data = vec![0u16; longest_data as usize / 2 + 1];
    let mut values = Vec::new();
    let mut index = 0;
    loop {
        let mut name_len = names.len() as u32;
        let mut data_len = (data.len() * 2) as u32;
        let mut kind = 0u32;
        // SAFETY: `names` and `data` are writable for the lengths passed (characters and bytes).
        let status = unsafe {
            RegEnumValueW(
                handle.0,
                index,
                names.as_mut_ptr(),
                &mut name_len,
                ptr::null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut data_len,
            )
        };
        match status {
            ERROR_SUCCESS => {}
            ERROR_NO_MORE_ITEMS => break,
            // A value grew since the lengths were read.
            ERROR_MORE_DATA => {
                names.resize(names.len() * 2, 0);
                data.resize(data.len() * 2, 0);
                continue;
            }
            code => return Err(os_message(code)),
        }
        if kind == REG_SZ {
            let text = &data[..(data_len as usize / 2).min(data.len())];
            let text = text.split(|&unit| unit == 0).next().unwrap_or_default();
            values.push((
                String::from_utf16_lossy(&names[..name_len as usize]),
                String::from_utf16_lossy(text),
            ));
        }
        index += 1;
    }
    Ok(values)
}
