//! Registry reads and the session id, for `probes`; registry writes and the firewall rules' key, for
//! `setup`.

use std::ffi::{CStr, c_char};
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapFree};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_32KEY,
    REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_ANY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RRF_SUBKEY_WOW6432KEY, RegCloseKey, RegCreateKeyExW, RegEnumValueW, RegGetValueW,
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

/// A `REG_DWORD` under `HKEY_LOCAL_MACHINE` in the 32-bit view (`WOW6432Node` on 64-bit Windows; the same
/// key on 32-bit Windows and in a 32-bit WINE prefix).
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
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6432KEY,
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

/// Whether a value exists under `HKEY_LOCAL_MACHINE`, in the 32-bit view.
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
            RRF_RT_ANY | RRF_SUBKEY_WOW6432KEY,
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

/// Sets a `REG_DWORD` under `HKEY_LOCAL_MACHINE` in the 32-bit view, making the key if needed. Needs an
/// administrator.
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
            KEY_SET_VALUE | KEY_WOW64_32KEY,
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

/// A C string from WINE, or `None` for a null pointer.
///
/// # Safety
/// `text` is null or points to a NUL-terminated string that stays valid while it is read.
unsafe fn wine_text(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: not null, so a NUL-terminated string valid while read (the caller's promise).
    let text = unsafe { CStr::from_ptr(text) };
    Some(text.to_string_lossy().into_owned())
}

/// WINE's version and host system (`Linux 6.8.0`), when this runs under WINE: its `ntdll` exports
/// `wine_get_version` and `wine_get_host_version`, which Windows' does not.
pub(crate) fn wine() -> Option<(String, Option<String>)> {
    let ntdll = wide("ntdll.dll");
    // SAFETY: the name is NUL-terminated; `ntdll` is loaded in every process and the handle is not freed.
    let module = unsafe { GetModuleHandleW(ntdll.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: the export name is NUL-terminated ASCII; a missing export gives `None`.
    let get_version = unsafe { GetProcAddress(module, c"wine_get_version".as_ptr().cast()) }?;
    // SAFETY: WINE's `const char *wine_get_version(void)` uses the C calling convention, and the
    // address is that export's.
    let get_version = unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn() -> *const c_char,
        >(get_version)
    };
    // SAFETY: a call without arguments; the result is a static string or null.
    let version = unsafe { wine_text(get_version()) }?;
    // SAFETY: as above, for `wine_get_host_version`.
    let host = unsafe { GetProcAddress(module, c"wine_get_host_version".as_ptr().cast()) }
        .and_then(|get_host| {
            // SAFETY: WINE's `void wine_get_host_version(const char **sysname, const char **release)`,
            // C calling convention.
            let get_host = unsafe {
                std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "C" fn(*mut *const c_char, *mut *const c_char),
                >(get_host)
            };
            let (mut system, mut release) = (ptr::null(), ptr::null());
            // SAFETY: both out pointers are valid for writing; WINE fills them with static strings.
            unsafe { get_host(&mut system, &mut release) };
            // SAFETY: null or static NUL-terminated strings from WINE.
            let (system, release) = unsafe { (wine_text(system), wine_text(release)) };
            match (system, release) {
                (Some(system), Some(release)) => Some(format!("{system} {release}")),
                (Some(system), None) => Some(system),
                _ => None,
            }
        });
    Some((version, host))
}

/// A `REG_SZ` under `HKEY_CURRENT_USER`: `Ok(None)` when the key or value does not exist. (WINE keeps its
/// DLL overrides there.)
pub(crate) fn hkcu_string(key: &str, value: &str) -> Result<Option<String>, String> {
    let key = wide(key);
    let value = wide(value);
    let mut size = 0u32;
    // SAFETY: the names are NUL-terminated; with a null buffer the call only reports the size in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return Ok(None),
        code => return Err(os_message(code)),
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2) + 1];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: `buffer` is writable for `size` bytes; the names are NUL-terminated.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => {
            let units = &buffer[..(size as usize / 2).min(buffer.len())];
            let text = units.split(|&u| u == 0).next().unwrap_or_default();
            Ok(Some(String::from_utf16_lossy(text)))
        }
        ERROR_FILE_NOT_FOUND => Ok(None),
        code => Err(os_message(code)),
    }
}

/// Under WINE, the Linux path of a Windows one, from `kernel32`'s `wine_get_unix_file_name`; `None`
/// elsewhere or when WINE cannot map it.
pub(crate) fn wine_unix_path(path: &std::path::Path) -> Option<String> {
    let kernel32 = wide("kernel32.dll");
    // SAFETY: the name is NUL-terminated; `kernel32` is loaded in every process and not freed here.
    let module = unsafe { GetModuleHandleW(kernel32.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: the export name is NUL-terminated ASCII; a missing export (real Windows) gives `None`.
    let export = unsafe { GetProcAddress(module, c"wine_get_unix_file_name".as_ptr().cast()) }?;
    // SAFETY: WINE's `char *wine_get_unix_file_name(const WCHAR *dos)` uses the C calling convention,
    // and the address is that export's.
    let to_unix = unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn(*const u16) -> *mut c_char,
        >(export)
    };
    let dos = wide(path);
    // SAFETY: `dos` is NUL-terminated and outlives the call.
    let unix = unsafe { to_unix(dos.as_ptr()) };
    // SAFETY: null, or a NUL-terminated string WINE allocated on the process heap.
    let text = unsafe { wine_text(unix) };
    if !unix.is_null() {
        // SAFETY: WINE allocated it with HeapAlloc on the process heap; it is freed once, after reading.
        unsafe { HeapFree(GetProcessHeap(), 0, unix.cast()) };
    }
    text
}

/// WINE's `kernel32!wine_get_dos_file_name`: the Windows path of a Linux one (`C:\…` inside the prefix,
/// else `Z:\…`). `None` on Windows, or when WINE has no name for it.
pub(crate) fn wine_dos_path(unix: &str) -> Option<std::path::PathBuf> {
    let kernel32 = wide("kernel32.dll");
    // SAFETY: the name is NUL-terminated; `kernel32` is loaded in every process and not freed here.
    let module = unsafe { GetModuleHandleW(kernel32.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: the export name is NUL-terminated ASCII; a missing export (real Windows) gives `None`.
    let export = unsafe { GetProcAddress(module, c"wine_get_dos_file_name".as_ptr().cast()) }?;
    // SAFETY: WINE's `WCHAR *wine_get_dos_file_name(const char *unix)` uses the C calling convention, and
    // the address is that export's.
    let to_dos = unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn(*const c_char) -> *mut u16,
        >(export)
    };
    let unix = std::ffi::CString::new(unix).ok()?;
    // SAFETY: `unix` is NUL-terminated and outlives the call.
    let dos = unsafe { to_dos(unix.as_ptr()) };
    if dos.is_null() {
        return None;
    }
    let mut len = 0;
    // SAFETY: WINE returns a NUL-terminated wide string; reading stops at the NUL.
    while unsafe { *dos.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read from the string.
    let text = String::from_utf16(unsafe { std::slice::from_raw_parts(dos, len) }).ok();
    // SAFETY: WINE allocated it with HeapAlloc on the process heap; it is freed once, after reading.
    unsafe { HeapFree(GetProcessHeap(), 0, dos.cast()) };
    text.map(std::path::PathBuf::from)
}
