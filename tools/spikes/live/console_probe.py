"""Type lines into a dedicated server's console and print what each one made it print (spike S6).

For every line: read the console's lines from memory, type the line (WM_CHAR + Enter, as hd2sm does), wait,
read again, and print the lines that appeared. Lines starting with '@' are not typed: '@wait 5' waits 5 s,
'@show' prints the last 20 console lines. Nothing is vetted: scratch servers only.

usage: console_probe.py <pid> <line> [<line> ...]
       console_probe.py <pid> --file lines.txt

Windows only; standard library only.
"""
import sys
import time

sys.path.insert(0, __file__.rsplit("\\", 1)[0].rsplit("/", 1)[0])
import dump_players as mem  # noqa: E402
import read_console_output as console  # noqa: E402
import type_line  # noqa: E402

WAIT = 0.8


def new_lines(before, after):
    """The lines at the end of `after` that `before` did not end with (the window keeps 100)."""
    for keep in range(min(len(before), len(after)), -1, -1):
        if keep == 0 or before[-keep:] == after[:keep]:
            return after[keep:]
    return after


def type_raw(hwnd, line):
    for c in line:
        type_line.user32.PostMessageW(hwnd, type_line.WM_CHAR, ord(c), 0)
        time.sleep(0.005)
    type_line.user32.PostMessageW(hwnd, type_line.WM_KEYDOWN, type_line.VK_RETURN, 0)


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    pid = int(sys.argv[1])
    lines = sys.argv[2:]
    if lines[0] == "--file":
        lines = open(lines[1], encoding="utf-8").read().splitlines()
    handle = mem.open_process(pid)
    hwnd, title = type_line.console_window(pid)
    if not hwnd:
        sys.exit(f"process {pid} has no console window")
    for line in lines:
        if line.startswith("@wait"):
            time.sleep(float(line.split()[1]))
            continue
        _, before = console.console_lines(handle)
        if line == "@show":
            print("== last 20 lines")
            for text in before[-20:]:
                print(f"  | {text}")
            continue
        type_raw(hwnd, line)
        time.sleep(WAIT)
        _, after = console.console_lines(handle)
        shown = line if len(line) <= 70 else f"{line[:40]}…{line[-20:]} ({len(line)} chars)"
        print(f"== typed {shown!r}")
        for text in new_lines(before, after):
            extra = f"   [{len(text)} chars]" if len(text) > 70 else ""
            print(f"  | {text if len(text) <= 110 else text[:60] + '…' + text[-30:]}{extra}")


if __name__ == "__main__":
    main()
