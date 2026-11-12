//! Typing into a server's console window, as both reference managers do: one `WM_CHAR` per character,
//! then `WM_KEYDOWN VK_RETURN`. Messages are posted, so the window does not need focus and a hung
//! server cannot block the caller.

use std::thread::sleep;
use std::time::Duration;

use hd2sm_core::console::ConsoleLine;
use hd2sm_core::host::{ConsoleSink, HostError};
use windows_sys::Win32::Foundation::{FALSE, HWND};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CHAR, WM_KEYDOWN};

use super::util::os_error;
use super::window::is_window;

/// A server's console window. Owned by the server's console writer thread, which types lines one at a
/// time so two senders never interleave characters.
#[derive(Debug)]
pub struct WinConsole {
    /// Kept as an integer so the type can move to the writer thread.
    hwnd: usize,
    char_delay: Duration,
    line_delay: Duration,
}

impl WinConsole {
    pub const DEFAULT_CHAR_DELAY: Duration = Duration::from_millis(5);
    pub const DEFAULT_LINE_DELAY: Duration = Duration::from_millis(30);

    pub(crate) fn new(hwnd: HWND) -> Self {
        Self {
            hwnd: hwnd as usize,
            char_delay: Self::DEFAULT_CHAR_DELAY,
            line_delay: Self::DEFAULT_LINE_DELAY,
        }
    }

    pub fn with_delays(mut self, per_char: Duration, per_line: Duration) -> Self {
        self.char_delay = per_char;
        self.line_delay = per_line;
        self
    }

    fn hwnd(&self) -> HWND {
        self.hwnd as HWND
    }

    /// Types any text followed by Enter. Production code types [`ConsoleLine`]s through
    /// [`ConsoleSink::type_line`]; this is for test doubles that understand extra commands.
    pub fn type_raw(&mut self, text: &str) -> Result<(), HostError> {
        let hwnd = self.hwnd();
        if !is_window(hwnd) {
            return Err(HostError::NoWindow);
        }
        for unit in text.encode_utf16() {
            // SAFETY: WM_CHAR carries the character in `wparam` and no pointers.
            if unsafe { PostMessageW(hwnd, WM_CHAR, usize::from(unit), 0) } == FALSE {
                return Err(os_error("PostMessageW"));
            }
            sleep(self.char_delay);
        }
        // SAFETY: WM_KEYDOWN carries the key code in `wparam` and no pointers.
        if unsafe { PostMessageW(hwnd, WM_KEYDOWN, usize::from(VK_RETURN), 0) } == FALSE {
            return Err(os_error("PostMessageW"));
        }
        sleep(self.line_delay);
        Ok(())
    }
}

impl ConsoleSink for WinConsole {
    fn type_line(&mut self, line: &ConsoleLine) -> Result<(), HostError> {
        self.type_raw(line.as_str())
    }
}
