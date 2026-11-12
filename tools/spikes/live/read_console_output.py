"""Print what a dedicated server's console window shows, read from its memory (spike S7, docs/05-spikes.md).

The console object is a singleton behind the global pointer at 0x009E7EAC (Sabre Squadron build). It keeps
the window's lines in a C++ std::list at +0x30, newest first, with the count at +0x34 and at most 100 lines.
Each list node is {next, prev, char *line}. Read-only (PROCESS_VM_READ); lines added while it reads may be
missed or doubled.

usage: read_console_output.py <pid> [--last N] [--console-pointer 0x9E7EAC]

Windows only; standard library only.
"""
import argparse
import sys

sys.path.insert(0, __file__.rsplit("\\", 1)[0].rsplit("/", 1)[0])
import dump_players as mem  # noqa: E402  (shares the process-reading helpers)

CONSOLE_POINTER = 0x9E7EAC  # absolute: the 32-bit server loads at 0x400000
LIST_OFFSET, COUNT_OFFSET = 0x30, 0x34
MAX_LINES = 100


def read_c_string(handle, address, limit=512):
    data = b""
    while len(data) < limit:
        try:
            chunk = mem.read(handle, address + len(data), 64)
        except OSError:
            break
        end = chunk.find(b"\0")
        if end >= 0:
            return (data + chunk[:end]).decode("cp1252", errors="replace")
        data += chunk
    return data.decode("cp1252", errors="replace")


def console_lines(handle, console_pointer=CONSOLE_POINTER):
    console = mem.read_pointer(handle, console_pointer, 4)
    if console == 0:
        return None, []
    head = mem.read_pointer(handle, console + LIST_OFFSET, 4)
    count = mem.read_pointer(handle, console + COUNT_OFFSET, 4)
    lines = []
    node = mem.read_pointer(handle, head, 4)  # head->next: the newest line
    while node != head and len(lines) < min(count, MAX_LINES):
        text = mem.read_pointer(handle, node + 8, 4)
        lines.append(read_c_string(handle, text) if text else "")
        node = mem.read_pointer(handle, node, 4)
    lines.reverse()  # oldest first, as the window shows them
    return console, lines


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pid", type=int)
    parser.add_argument("--last", type=int, default=100)
    parser.add_argument("--console-pointer", type=lambda s: int(s, 0), default=CONSOLE_POINTER)
    args = parser.parse_args()
    handle = mem.open_process(args.pid)
    try:
        console, lines = console_lines(handle, args.console_pointer)
        if console is None:
            print("no console object yet")
            return
        print(f"console object at {console:#x}, {len(lines)} line(s)")
        for line in lines[-args.last:]:
            print(f"  | {line}")
    finally:
        mem.kernel32.CloseHandle(handle)


if __name__ == "__main__":
    main()
