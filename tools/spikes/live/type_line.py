"""Type one raw line into a dedicated server's console window (live check, docs/04-live-check.md).

Types the way hd2sm and both reference managers do: one posted WM_CHAR per character, then WM_KEYDOWN
VK_RETURN, to the process's top-level window whose title contains "console", or starts with "hd2sm - " (the
title hd2sm gives the windows of the servers it runs). Nothing is vetted: this is
for deliberate tests (`kickplayer 0`, `quit`, `listplayers`) on a scratch server, never for a real one.

usage: type_line.py <pid> <line>

Windows only; standard library only.
"""
import ctypes
import ctypes.wintypes as wt
import sys
import time

user32 = ctypes.WinDLL("user32", use_last_error=True)
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
user32.EnumWindows.argtypes = [WNDENUMPROC, wt.LPARAM]
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
WM_CHAR, WM_KEYDOWN, VK_RETURN = 0x0102, 0x0100, 0x0D


def console_window(pid):
    found = []

    def visit(hwnd, _):
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid:
            title = ctypes.create_unicode_buffer(256)
            user32.GetWindowTextW(hwnd, title, 256)
            text = title.value.lower()
            if "console" in text or text.startswith("hd2sm - "):
                found.append((hwnd, title.value))
        return True

    user32.EnumWindows(WNDENUMPROC(visit), 0)
    return found[0] if found else (None, None)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    pid, line = int(sys.argv[1]), sys.argv[2]
    hwnd, title = console_window(pid)
    if not hwnd:
        sys.exit(f"process {pid} has no window titled ...console... or hd2sm - ...")
    for c in line:
        if not user32.PostMessageW(hwnd, WM_CHAR, ord(c), 0):
            sys.exit(f"PostMessageW failed: {ctypes.get_last_error()}")
        time.sleep(0.005)
    user32.PostMessageW(hwnd, WM_KEYDOWN, VK_RETURN, 0)
    print(f"typed {line!r} into {title!r}")


if __name__ == "__main__":
    main()
