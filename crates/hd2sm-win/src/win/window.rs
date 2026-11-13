//! Finding a server's console window and talking to it without ever blocking on a hung window.

use windows_sys::Win32::Foundation::{FALSE, HWND, LPARAM, TRUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL, WM_SETTEXT,
};
use windows_sys::core::BOOL;

use super::util::wide;

const RESPONSE_TIMEOUT_MS: u32 = 1_000;

#[derive(Default)]
struct Search {
    pid: u32,
    console: Option<HWND>,
    server: Option<HWND>,
    titled: Option<HWND>,
    any: Option<HWND>,
}

fn text_of(hwnd: HWND, get: unsafe extern "system" fn(HWND, *mut u16, i32) -> i32) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: `buffer` is writable for the length passed; the call writes at most that many units.
    let len = unsafe { get(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    let len = usize::try_from(len).unwrap_or(0).min(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

/// Per top-level window: keep the best candidate belonging to the process.
unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `&mut Search` that `find_console_window` passes to `EnumWindows`; it lives
    // for the whole enumeration and nothing else touches it meanwhile.
    let search = unsafe { &mut *(lparam as *mut Search) };
    let mut pid = 0u32;
    // SAFETY: `hwnd` comes from the enumeration; `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != search.pid {
        return TRUE;
    }
    let class = text_of(hwnd, GetClassNameW);
    if class == "IME" || class == "MSCTFIME UI" {
        // Input-method helper windows every GUI thread owns; typing into them does nothing.
        return TRUE;
    }
    let title = text_of(hwnd, GetWindowTextW).to_lowercase();
    // hd2sm retitles the console window it found (`hd2sm - <server>`): after a restart of hd2sm that is
    // how it is found again (security review D8).
    if title.contains("console") || title.starts_with("hd2sm - ") {
        search.console = Some(hwnd);
        return FALSE;
    }
    let slot = if title.contains("server") {
        &mut search.server
    } else if !title.is_empty() {
        &mut search.titled
    } else {
        &mut search.any
    };
    slot.get_or_insert(hwnd);
    TRUE
}

/// The process's console window: a title containing "console" (as spectre picks it), else "server",
/// else any titled window, else any window that is not an input-method helper.
pub(crate) fn find_console_window(pid: u32) -> Option<HWND> {
    let mut search = Search {
        pid,
        ..Search::default()
    };
    // SAFETY: `visit` only uses `lparam` as the `Search` passed here, which outlives the call. The return
    // value is FALSE when `visit` stops early, which is not an error.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    search
        .console
        .or(search.server)
        .or(search.titled)
        .or(search.any)
}

pub(crate) fn is_window(hwnd: HWND) -> bool {
    // SAFETY: `IsWindow` accepts any value and only reports whether it names a window.
    unsafe { IsWindow(hwnd) != FALSE }
}

/// Whether the window processes messages within a second; `None` if the window is gone.
pub(crate) fn responds(hwnd: HWND) -> Option<bool> {
    if !is_window(hwnd) {
        return None;
    }
    let mut result = 0usize;
    // SAFETY: WM_NULL carries no pointers; `result` is a valid out pointer. SMTO_ABORTIFHUNG and the
    // timeout keep a hung window from blocking us.
    let answered = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            RESPONSE_TIMEOUT_MS,
            &mut result,
        )
    };
    Some(answered != 0)
}

/// Retitles the window (best effort: a hung window keeps its old title).
pub(crate) fn set_title(hwnd: HWND, title: &str) {
    let text = wide(title);
    let mut result = 0usize;
    // SAFETY: WM_SETTEXT is marshalled across processes by the system; `text` is NUL-terminated and
    // lives until the call returns (it waits at most the timeout).
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_SETTEXT,
            0,
            text.as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            RESPONSE_TIMEOUT_MS,
            &mut result,
        )
    };
}
