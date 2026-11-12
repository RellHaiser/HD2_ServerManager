"""Show or hide a dedicated server's console window (live check, docs/04-live-check.md).

hd2sm starts the server with its window hidden. Showing it lets a person read what the console prints
(`listplayers`, error messages) and type into it directly. Typing there bypasses hd2sm's checks, which is
the point for the deliberate tests in the live check and a hazard otherwise.

usage:
  show_console.py <pid>           list the process's top-level windows and show the console one(s)
  show_console.py <pid> --hide    hide them again

Windows only; standard library only.
"""
import argparse
import ctypes
import ctypes.wintypes as wt

user32 = ctypes.WinDLL("user32", use_last_error=True)
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
user32.EnumWindows.argtypes = [WNDENUMPROC, wt.LPARAM]
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetWindowTextW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.ShowWindow.argtypes = [wt.HWND, ctypes.c_int]
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.SetForegroundWindow.argtypes = [wt.HWND]
SW_HIDE, SW_SHOWNORMAL = 0, 1


def windows_of(pid):
    found = []

    def visit(hwnd, _):
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid:
            title = ctypes.create_unicode_buffer(256)
            user32.GetWindowTextW(hwnd, title, 256)
            found.append((hwnd, title.value, bool(user32.IsWindowVisible(hwnd))))
        return True

    user32.EnumWindows(WNDENUMPROC(visit), 0)
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pid", type=int)
    parser.add_argument("--hide", action="store_true")
    args = parser.parse_args()
    windows = windows_of(args.pid)
    if not windows:
        print(f"process {args.pid} has no top-level windows")
        return
    for hwnd, title, visible in windows:
        console = "console" in title.lower()
        action = ""
        if console:
            user32.ShowWindow(hwnd, SW_HIDE if args.hide else SW_SHOWNORMAL)
            if not args.hide:
                user32.SetForegroundWindow(hwnd)
            action = " -> hidden" if args.hide else " -> shown"
        print(f"{int(hwnd or 0):#010x}  {'visible' if visible else 'hidden '}  {title!r}{action}")


if __name__ == "__main__":
    main()
