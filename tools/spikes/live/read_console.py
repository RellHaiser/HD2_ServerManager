"""Print the text of a dedicated server's console window and its child controls (live check, S7).

Reads with WM_GETTEXT only; nothing is typed or clicked.

usage: read_console.py <pid> [--tail N]

Windows only; standard library only.
"""
import argparse
import ctypes
import ctypes.wintypes as wt

user32 = ctypes.WinDLL("user32", use_last_error=True)
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
user32.EnumWindows.argtypes = [WNDENUMPROC, wt.LPARAM]
user32.EnumChildWindows.argtypes = [wt.HWND, WNDENUMPROC, wt.LPARAM]
user32.GetWindowThreadProcessId.argtypes = [wt.HWND, ctypes.POINTER(wt.DWORD)]
user32.GetClassNameW.argtypes = [wt.HWND, wt.LPWSTR, ctypes.c_int]
user32.SendMessageTimeoutW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM, wt.UINT, wt.UINT,
                                       ctypes.POINTER(ctypes.c_size_t)]
user32.SendMessageTimeoutW.restype = ctypes.c_ssize_t
WM_GETTEXT, WM_GETTEXTLENGTH = 0x000D, 0x000E
SMTO_ABORTIFHUNG = 0x0002


def text_of(hwnd):
    length = ctypes.c_size_t()
    if not user32.SendMessageTimeoutW(hwnd, WM_GETTEXTLENGTH, 0, 0, SMTO_ABORTIFHUNG, 2000,
                                      ctypes.byref(length)):
        return None
    buffer = ctypes.create_unicode_buffer(length.value + 1)
    copied = ctypes.c_size_t()
    user32.SendMessageTimeoutW(hwnd, WM_GETTEXT, length.value + 1, ctypes.cast(buffer, ctypes.c_void_p).value,
                               SMTO_ABORTIFHUNG, 2000, ctypes.byref(copied))
    return buffer.value


def class_of(hwnd):
    name = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, name, 256)
    return name.value


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pid", type=int)
    parser.add_argument("--tail", type=int, default=40, help="lines of each control's text to print")
    args = parser.parse_args()
    tops = []

    def visit_top(hwnd, _):
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == args.pid:
            tops.append(hwnd)
        return True

    user32.EnumWindows(WNDENUMPROC(visit_top), 0)
    for top in tops:
        windows = [top]
        user32.EnumChildWindows(top, WNDENUMPROC(lambda h, _: windows.append(h) or True), 0)
        for hwnd in windows:
            text = text_of(hwnd)
            label = f"{'window' if hwnd == top else '  child'} {int(hwnd or 0):#010x} [{class_of(hwnd)}]"
            if text is None:
                print(f"{label}: (not answering)")
                continue
            lines = text.replace("\r\n", "\n").split("\n")
            if len(lines) <= 1:
                print(f"{label}: {text!r}")
            else:
                print(f"{label}: {len(lines)} lines, last {min(args.tail, len(lines))}:")
                for line in lines[-args.tail:]:
                    print(f"      | {line}")


if __name__ == "__main__":
    main()
