//! Read-only looks at the host for `doctor` (`docs/02-plan.md` §14). Nothing here changes the system;
//! changing it is `hd2sm setup`'s job ([`crate::setup`]). Off Windows every probe answers "unknown".

use std::path::PathBuf;

/// The Windows session hd2sm runs in. Game servers crash in session 0 (spike S1).
pub fn session_id() -> Option<u32> {
    #[cfg(windows)]
    {
        crate::win::system::session_id()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// A `REG_DWORD` under `HKEY_LOCAL_MACHINE`: `Ok(None)` when the key or value does not exist.
pub fn hklm_dword(key: &str, value: &str) -> Result<Option<u32>, String> {
    #[cfg(windows)]
    {
        crate::win::system::hklm_dword(key, value)
    }
    #[cfg(not(windows))]
    {
        let _ = (key, value);
        Err("not on Windows".into())
    }
}

/// Whether a value exists under `HKEY_LOCAL_MACHINE` (its content is not read).
pub fn hklm_value_exists(key: &str, value: &str) -> Result<bool, String> {
    #[cfg(windows)]
    {
        crate::win::system::hklm_value_exists(key, value)
    }
    #[cfg(not(windows))]
    {
        let _ = (key, value);
        Err("not on Windows".into())
    }
}

/// The Windows folder (`%SystemRoot%`).
pub fn windows_dir() -> Option<PathBuf> {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from)
}

/// The `hosts` file.
pub fn hosts_file() -> Option<PathBuf> {
    windows_dir().map(|dir| dir.join(r"System32\drivers\etc\hosts"))
}

/// Whether the 32-bit DirectPlay library is installed (the DirectPlay Windows feature).
pub fn directplay_installed() -> Option<bool> {
    windows_dir().map(|dir| dir.join(r"SysWOW64\dpnet.dll").exists())
}
