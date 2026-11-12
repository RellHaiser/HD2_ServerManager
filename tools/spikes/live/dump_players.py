"""Dump a running dedicated server's player records, read-only (spike S4 live check, docs/04-live-check.md).

Reads the record array the way docs/03-spike-s4-player-table.md describes it, independently of hd2sm, so
hd2sm's reading can be checked against the raw bytes. Only reads (PROCESS_VM_READ); never writes.

usage:
  dump_players.py <pid>                       the real server's layout (PlayerLayout::DEDICATED_SERVER)
  dump_players.py <pid> --layout <file|->     another layout as JSON, e.g. `fake-ds --layout`
  dump_players.py <pid> --watch 2             print again every 2 seconds when anything changes (Ctrl+C ends)
  dump_players.py <pid> --hex                 add the first 0x40 bytes of each record

Windows only; standard library only.
"""
import argparse
import ctypes
import ctypes.wintypes as wt
import json
import socket
import struct
import sys
import time

DEDICATED_SERVER = {
    "pointer_rva": 0x5D6A50,
    "end_pointer_rva": 0x5D6A54,
    "pointer_size": 4,
    "slots": 32,
    "stride": 196,
    "id_offset": 0,
    "ip_offset": 4,
    "name_offset": 8,
    "name_len": 52,
}

PROCESS_QUERY_INFORMATION = 0x0400
PROCESS_VM_READ = 0x0010
LIST_MODULES_ALL = 0x03

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)
kernel32.OpenProcess.restype = wt.HANDLE
kernel32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
kernel32.ReadProcessMemory.argtypes = [wt.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t,
                                       ctypes.POINTER(ctypes.c_size_t)]
kernel32.CloseHandle.argtypes = [wt.HANDLE]
psapi.EnumProcessModulesEx.argtypes = [wt.HANDLE, ctypes.POINTER(wt.HMODULE), wt.DWORD,
                                       ctypes.POINTER(wt.DWORD), wt.DWORD]


def open_process(pid):
    handle = kernel32.OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, pid)
    if not handle:
        raise OSError(ctypes.get_last_error(), f"OpenProcess({pid}) failed")
    return handle


def image_base(handle):
    """The first module of a process is its exe."""
    modules = (wt.HMODULE * 1024)()
    needed = wt.DWORD()
    if not psapi.EnumProcessModulesEx(handle, modules, ctypes.sizeof(modules), ctypes.byref(needed),
                                      LIST_MODULES_ALL):
        raise OSError(ctypes.get_last_error(), "EnumProcessModulesEx failed")
    return modules[0] or 0


def read(handle, address, size):
    buffer = ctypes.create_string_buffer(size)
    done = ctypes.c_size_t()
    if not kernel32.ReadProcessMemory(handle, ctypes.c_void_p(address), buffer, size, ctypes.byref(done)) \
            or done.value != size:
        raise OSError(ctypes.get_last_error(), f"ReadProcessMemory({address:#x}, {size}) failed")
    return buffer.raw


def read_pointer(handle, address, size):
    return int.from_bytes(read(handle, address, size), "little")


def snapshot(handle, base, layout, show_hex):
    size = layout["pointer_size"]
    stride = layout["stride"]
    begin = read_pointer(handle, base + layout["pointer_rva"], size)
    end_rva = layout.get("end_pointer_rva")
    end = read_pointer(handle, base + end_rva, size) if end_rva is not None else None
    capacity = read_pointer(handle, base + end_rva + size, size) if end_rva is not None else None
    lines = [f"begin {begin:#x}  end {end:#x}" if end is not None
             else f"begin {begin:#x} (fixed array of {layout['slots']})"]
    if begin == 0:
        lines.append("no record array yet (nobody has connected since the server started)")
        return "\n".join(lines)
    if end is not None:
        span = end - begin
        if span < 0 or span % stride or span // stride > layout["slots"]:
            lines.append(f"BOUNDS LOOK WRONG: {span} bytes is not 0..{layout['slots']} records of {stride}")
            return "\n".join(lines)
        count = span // stride
        room = ""
        if capacity is not None and capacity >= end:  # a std::vector's third pointer; fake-ds has none
            room = f"; room for {(capacity - begin) // stride} before the array moves"
        lines.append(f"{count} record(s){room}")
    else:
        count = layout["slots"]
    table = read(handle, begin, count * stride) if count else b""
    for slot in range(count):
        record = table[slot * stride:(slot + 1) * stride]
        pid = struct.unpack_from("<I", record, layout.get("id_offset") or 0)[0] \
            if layout.get("id_offset") is not None else None
        ip = socket.inet_ntoa(record[layout["ip_offset"]:layout["ip_offset"] + 4])
        raw_name = record[layout["name_offset"]:layout["name_offset"] + layout["name_len"]]
        name = raw_name.split(b"\0", 1)[0].decode("cp1252", errors="replace")
        in_use = (pid is None or pid != 0) and name != ""
        extra = ""
        if stride >= 0xAC:
            # Seen in the live check: +0x3C is non-zero once the player is in the game (0 while loading),
            # +0xA2 is set for about 20 s after a kick, +0xA8 is when the server last heard from them.
            in_game = struct.unpack_from("<I", record, 0x3C)[0]
            flag_a2 = record[0xA2]
            heard = struct.unpack_from("<I", record, 0xA8)[0]
            extra = f"  in game(+3C)={'yes' if in_game else 'no '}  +A2={flag_a2}  last heard(+A8, ms)={heard}"
        id_text = f"id {pid:#010x}" if pid is not None else "id -"
        lines.append(f"  slot {slot:2}  {'IN USE' if in_use else 'free  '}  {id_text}  ip {ip:<15}  "
                     f"name {name!r}{extra}")
        if show_hex:
            for row in range(0, 0x40, 16):
                lines.append(f"      +{row:02x}: {record[row:row + 16].hex(' ')}")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pid", type=int)
    parser.add_argument("--layout", help="layout JSON file, or - for stdin (default: the real server's)")
    parser.add_argument("--watch", type=float, help="seconds between reads; prints only when changed")
    parser.add_argument("--hex", action="store_true", help="show the first 0x40 bytes of each record")
    args = parser.parse_args()
    layout = dict(DEDICATED_SERVER)
    if args.layout:
        text = sys.stdin.read() if args.layout == "-" else open(args.layout, encoding="utf-8").read()
        layout = json.loads(text)
    handle = open_process(args.pid)
    try:
        base = image_base(handle)
        print(f"process {args.pid}, exe loaded at {base:#x}")
        last = None
        while True:
            try:
                text = snapshot(handle, base, layout, args.hex)
            except OSError as error:
                text = f"read failed: {error}"
            if text != last:
                print(time.strftime("%H:%M:%S"), text, sep="\n", flush=True)
                last = text
            if not args.watch:
                break
            time.sleep(args.watch)
    except KeyboardInterrupt:
        pass
    finally:
        kernel32.CloseHandle(handle)


if __name__ == "__main__":
    main()
