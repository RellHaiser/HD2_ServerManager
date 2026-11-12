//! DirectPlay's helper process, `dpnsvr.exe` (found while building instances, Phase 4b;
//! `docs/02-plan.md` §8.2).
//!
//! A server that starts hosting launches `dpnsvr.exe` when none is running, and the helper inherits the
//! server's working directory: its game folder. The helper is shared by every DirectPlay program on the
//! machine and stays until about 20 s after the last one leaves. Windows cannot rename or delete a
//! folder that is some process's working directory, so the instance of whichever server started the
//! helper could not be rebuilt while any server ran. Measured on the real server: the helper's working
//! directory was the instance's `game` folder, the rename failed until it exited, and a server started
//! after hd2sm's own helper (0.5 s or more later) used that one instead of starting another.
//!
//! [`ensure_helper`] therefore starts the helper from its own system folder before a server is launched,
//! unless one is already running. It is best effort: if it cannot, the server starts its own as before.

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::time::Duration;

use windows_sys::Win32::Foundation::{FALSE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

const HELPER: &str = "dpnsvr.exe";
/// `CREATE_NO_WINDOW`.
const NO_WINDOW: u32 = 0x0800_0000;
/// Time for a freshly started helper to set itself up before the server looks for it.
const SETTLE: Duration = Duration::from_millis(500);

/// The 32-bit helper (the servers are 32-bit): `SysWOW64` on 64-bit Windows, else `System32`.
fn helper_path() -> Option<PathBuf> {
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    ["SysWOW64", "System32"]
        .into_iter()
        .map(|folder| windows.join(folder).join(HELPER))
        .find(|path| path.is_file())
}

/// Whether a process with this file name runs (any case).
fn running(name: &str) -> bool {
    // SAFETY: plain call; the result is checked before use.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: a successful snapshot returns a handle we own and must close.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let handle = snapshot.as_raw_handle();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    // SAFETY: `entry` is a valid PROCESSENTRY32W with `dwSize` set, as both calls require.
    let mut found = unsafe { Process32FirstW(handle, &mut entry) } != FALSE;
    while found {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(name) {
            return true;
        }
        // SAFETY: as above.
        found = unsafe { Process32NextW(handle, &mut entry) } != FALSE;
    }
    false
}

/// Starts DirectPlay's helper from its own folder unless it already runs (see the module notes).
/// Returns whether it started one.
pub(crate) fn ensure_helper() -> bool {
    if running(HELPER) {
        return false;
    }
    let Some(path) = helper_path() else {
        return false;
    };
    let Some(folder) = path.parent() else {
        return false;
    };
    let started = std::process::Command::new(&path)
        .current_dir(folder)
        .creation_flags(NO_WINDOW)
        .spawn()
        .is_ok();
    if started {
        std::thread::sleep(SETTLE);
    }
    started
}
