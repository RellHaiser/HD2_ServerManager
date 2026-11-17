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

/// Whether the DirectPlay Windows feature is turned on, as Windows reports it (`Win32_OptionalFeature`,
/// readable without elevation). Not by `SysWOW64\dpnet.dll`: Windows ships a stand-in of that file while
/// the feature is off (it offers to install the feature when a program loads it), so the file was there
/// on a fresh Windows Server 2022 whose servers could not run. `None` when Windows cannot say.
pub fn directplay_installed() -> Option<bool> {
    #[cfg(windows)]
    {
        let state = crate::shell::powershell(
            "(Get-CimInstance Win32_OptionalFeature -Filter \"Name='DirectPlay'\").InstallState",
            &[],
        )
        .ok()?;
        directplay_state(&state)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `InstallState`: 1 enabled, 2 disabled, 3 absent (nothing printed: the feature is not on this Windows),
/// 4 unknown.
#[cfg_attr(not(windows), allow(dead_code))]
fn directplay_state(state: &str) -> Option<bool> {
    match state.trim() {
        "1" => Some(true),
        "2" | "3" | "" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directplay_install_states() {
        assert_eq!(directplay_state("1\r\n"), Some(true));
        assert_eq!(directplay_state("2"), Some(false));
        assert_eq!(directplay_state("3"), Some(false));
        assert_eq!(directplay_state(""), Some(false));
        assert_eq!(directplay_state("4"), None);
    }

    #[cfg(windows)]
    #[test]
    fn directplay_is_read_from_windows() {
        assert!(directplay_installed().is_some());
    }
}
