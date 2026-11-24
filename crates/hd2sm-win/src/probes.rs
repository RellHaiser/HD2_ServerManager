//! Read-only looks at the host for `doctor` (`docs/02-plan.md` §14). Nothing here changes the system;
//! changing it is `hd2sm setup`'s job ([`crate::setup`]). Off Windows every probe answers "unknown".

use std::path::PathBuf;
use std::sync::OnceLock;

/// What hd2sm runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Platform {
    Windows,
    /// WINE (`docs/02-plan.md`, Phase 7): its version and, when it says, the host system.
    Wine {
        version: String,
        host: Option<String>,
    },
    /// Not Windows: tests and the portable crates on other systems.
    Other,
}

impl Platform {
    pub fn is_wine(&self) -> bool {
        matches!(self, Self::Wine { .. })
    }

    /// `Windows`, `WINE 9.0 on Linux 6.8.0`.
    pub fn describe(&self) -> String {
        match self {
            Self::Windows => "Windows".to_owned(),
            Self::Wine {
                version,
                host: Some(host),
            } => format!("WINE {version} on {host}"),
            Self::Wine {
                version,
                host: None,
            } => format!("WINE {version}"),
            Self::Other => "not Windows".to_owned(),
        }
    }
}

/// What hd2sm runs on, found once.
pub fn platform() -> &'static Platform {
    static PLATFORM: OnceLock<Platform> = OnceLock::new();
    PLATFORM.get_or_init(|| {
        #[cfg(windows)]
        {
            match crate::win::system::wine() {
                Some((version, host)) => Platform::Wine { version, host },
                None => Platform::Windows,
            }
        }
        #[cfg(not(windows))]
        {
            Platform::Other
        }
    })
}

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

/// A `REG_DWORD` under `HKEY_LOCAL_MACHINE`, in the 32-bit view (the game and DirectPlay are 32-bit):
/// `Ok(None)` when the key or value does not exist.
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

/// Whether a value exists under `HKEY_LOCAL_MACHINE`, in the 32-bit view (its content is not read).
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

/// The `hosts` file the server's name lookups use: Windows' own, or under WINE Linux's `/etc/hosts`
/// (WINE resolves names through Linux), read through `Z:`.
pub fn hosts_file() -> Option<PathBuf> {
    if platform().is_wine() {
        return Some(PathBuf::from(r"Z:\etc\hosts"));
    }
    windows_dir().map(|dir| dir.join(r"System32\drivers\etc\hosts"))
}

/// A path as the operator gave it, to a command or in `hd2sm.toml`.
///
/// A drive with no `\` after it (`C:HD2`) is refused: Windows reads it as a folder inside the current one
/// on that drive, and it is what a Linux shell leaves of an unquoted `C:\HD2` (found under WINE, 7f).
/// Under WINE a Linux path (`/home/op/HD2`) is taken too, as WINE names it (`C:\…` inside the prefix,
/// else `Z:\…`).
pub fn host_path(text: &str) -> Result<PathBuf, String> {
    let wine = platform().is_wine();
    if drive_relative(text) {
        let drive = &text[..2];
        let quoted = if wine {
            format!(
                " In a Linux shell, put Windows paths in single quotes ('{drive}\\…'), or give the Linux path."
            )
        } else {
            String::new()
        };
        return Err(format!(
            "`{text}` has no `\\` after `{drive}`, so Windows would read it as a folder inside the current \
             one on that drive: give the full path ({drive}\\…).{quoted}"
        ));
    }
    if wine && linux_absolute(text) {
        #[cfg(windows)]
        if let Some(dos) = crate::win::system::wine_dos_path(text) {
            return Ok(dos);
        }
        return Ok(z_drive(text));
    }
    Ok(PathBuf::from(text))
}

/// `C:` or `C:name`: a path relative to that drive's current folder.
fn drive_relative(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'))
}

/// `/home/op`, not `//server/share`.
fn linux_absolute(text: &str) -> bool {
    text.starts_with('/') && !text.starts_with("//")
}

/// WINE's `Z:` drive is Linux's `/`.
fn z_drive(text: &str) -> PathBuf {
    PathBuf::from(format!("Z:{}", text.replace('/', "\\")))
}

/// Under WINE, the Linux path of a Windows one (for instructions run outside WINE); `None` elsewhere.
pub fn unix_path(path: &std::path::Path) -> Option<String> {
    #[cfg(windows)]
    {
        if platform().is_wine() {
            return crate::win::system::wine_unix_path(path);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// Under WINE, the prefix (`WINEPREFIX`): the Linux folder above `C:`'s `drive_c`.
pub fn wine_prefix() -> Option<String> {
    let drive = unix_path(std::path::Path::new("C:\\"))?;
    prefix_of(&drive)
}

fn prefix_of(drive_c: &str) -> Option<String> {
    drive_c
        .trim_end_matches('/')
        .strip_suffix("/drive_c")
        .map(str::to_owned)
}

/// Under WINE, the Linux user's home folder. WINE passes Linux's `HOME` on as `WINEHOME` (as it does
/// `PATH`, `TEMP` and `TMP`); the WINE admin's trial found no `HOME` (7f). `HOME` is tried after it.
pub fn linux_home() -> Option<String> {
    if !platform().is_wine() {
        return None;
    }
    ["WINEHOME", "HOME"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|home| home.starts_with('/'))
}

/// Under WINE, whether Microsoft's DirectPlay is in the prefix, as `winetricks directplay` leaves it: a
/// real `dpnet.dll` in `system32` (not WINE's stand-in) and WINE told to use it (`native` for `dpnet`
/// under `HKCU\Software\Wine\DllOverrides`, which winetricks names `*dpnet`). WINE's own DirectPlay
/// cannot host the servers (W1).
fn wine_directplay() -> Option<bool> {
    let dll = windows_dir()?.join(r"system32\dpnet.dll");
    let microsofts = match std::fs::read(&dll) {
        Ok(bytes) => !is_wine_stand_in(&bytes),
        Err(_) => false,
    };
    #[cfg(windows)]
    let overridden = {
        let mut native = false;
        for name in DPNET_OVERRIDES {
            match crate::win::system::hkcu_string(r"Software\Wine\DllOverrides", name) {
                Ok(Some(value)) => {
                    native = prefers_native(&value);
                    break;
                }
                Ok(None) => {}
                Err(_) => return None,
            }
        }
        native
    };
    #[cfg(not(windows))]
    let overridden = false;
    Some(microsofts && overridden)
}

/// The names a `DllOverrides` entry for `dpnet.dll` may have: `*dpnet`, as winetricks writes it, or
/// `dpnet`, as winecfg does. The first found counts.
const DPNET_OVERRIDES: [&str; 2] = ["*dpnet", "dpnet"];

/// WINE's own DLLs in a prefix's `system32` are stand-ins that say so.
fn is_wine_stand_in(bytes: &[u8]) -> bool {
    [
        b"Wine builtin DLL".as_slice(),
        b"Wine placeholder DLL".as_slice(),
    ]
    .iter()
    .any(|mark| bytes.windows(mark.len()).any(|w| w == *mark))
}

/// A `DllOverrides` value that has WINE load the DLL from the prefix first (`native`, `native,builtin`,
/// `n,b`).
fn prefers_native(value: &str) -> bool {
    matches!(value.split(',').next().map(str::trim), Some("native" | "n"))
}

/// Whether the DirectPlay Windows feature is turned on, as Windows reports it (`Win32_OptionalFeature`,
/// readable without elevation). Not by `SysWOW64\dpnet.dll`: Windows ships a stand-in of that file while
/// the feature is off (it offers to install the feature when a program loads it), so the file was there
/// on a fresh Windows Server 2022 whose servers could not run. `None` when Windows cannot say.
pub fn directplay_installed() -> Option<bool> {
    if platform().is_wine() {
        return wine_directplay();
    }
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
    fn paths_as_given() {
        assert!(drive_relative("C:HD2"));
        assert!(drive_relative("c:"));
        assert!(!drive_relative(r"C:\HD2"));
        assert!(!drive_relative("C:/HD2"));
        assert!(!drive_relative("HD2"));
        assert!(!drive_relative(r"\\server\share"));
        let refused = host_path("C:HD2").unwrap_err();
        assert!(refused.contains(r"C:\…"), "{refused}");
        assert_eq!(host_path(r"C:\HD2").unwrap(), PathBuf::from(r"C:\HD2"));
        assert_eq!(host_path("data").unwrap(), PathBuf::from("data"));
        assert!(linux_absolute("/home/op/HD2"));
        assert!(!linux_absolute("//server/share"));
        assert_eq!(z_drive("/home/op/HD2"), PathBuf::from(r"Z:\home\op\HD2"));
        if !platform().is_wine() {
            assert_eq!(host_path("/home/op").unwrap(), PathBuf::from("/home/op"));
        }
    }

    #[test]
    fn the_wine_prefix_from_its_c_drive() {
        assert_eq!(
            prefix_of("/home/op/.wine-hd2/drive_c/").as_deref(),
            Some("/home/op/.wine-hd2")
        );
        assert_eq!(prefix_of("/mnt/c"), None);
    }

    #[test]
    fn microsofts_directplay_under_wine() {
        let stand_in = b"MZ\x90\0........Wine builtin DLL\0....".to_vec();
        assert!(is_wine_stand_in(&stand_in));
        assert!(is_wine_stand_in(b"MZ..Wine placeholder DLL.."));
        assert!(!is_wine_stand_in(
            b"MZ\x90\0 This program cannot be run in DOS mode."
        ));
        for value in ["native", "native,builtin", "n,b", " native "] {
            assert!(prefers_native(value), "{value}");
        }
        for value in ["builtin", "builtin,native", "", "disabled"] {
            assert!(!prefers_native(value), "{value}");
        }
    }

    #[test]
    fn the_platform_is_found() {
        let platform = platform();
        if cfg!(windows) {
            // CI and the development machines are real Windows; under WINE this says so instead.
            assert!(
                matches!(platform, Platform::Windows | Platform::Wine { .. }),
                "{platform:?}"
            );
        } else {
            assert_eq!(platform, &Platform::Other);
        }
        assert_eq!(
            Platform::Wine {
                version: "9.0".into(),
                host: Some("Linux 6.8.0".into())
            }
            .describe(),
            "WINE 9.0 on Linux 6.8.0"
        );
        assert!(
            Platform::Wine {
                version: "9.0".into(),
                host: None
            }
            .is_wine()
        );
    }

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
