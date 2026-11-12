//! Small helpers shared by the Win32 modules.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use hd2sm_core::host::HostError;
use windows_sys::Win32::Foundation::FILETIME;

/// NUL-terminated UTF-16 for Win32 calls.
pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

pub(crate) fn path_from_wide(units: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(units))
}

/// The calling thread's last Win32 error as a [`HostError`].
pub(crate) fn os_error(operation: &'static str) -> HostError {
    HostError::Os {
        operation,
        message: io::Error::last_os_error().to_string(),
    }
}

pub(crate) fn filetime(time: &FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub(crate) const ZERO_FILETIME: FILETIME = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
};

/// Windows paths compare without regard to case, separator style or the `\\?\` prefix.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    fn normal(path: &Path) -> String {
        let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
        text.strip_prefix(r"\\?\")
            .map(str::to_owned)
            .unwrap_or(text)
    }
    normal(a) == normal(b)
}
