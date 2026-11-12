"""Find code that embeds absolute addresses (32-bit x86 immediates and displacements).

usage: find_refs.py <exe> <hex address> [<hex address> ...]
Prints each hit as a VA, with the bytes around it. Assumes the .text section's raw offset equals its RVA
(true for the HD2 DS builds) and the image base 0x400000.
"""
import struct
import sys

BASE = 0x400000
data = open(sys.argv[1], "rb").read()
pe = struct.unpack_from("<I", data, 0x3C)[0]
opt_size = struct.unpack_from("<H", data, pe + 20)[0]
sec = pe + 24 + opt_size
name, vsize, va, rsize, rptr = struct.unpack_from("<8sIIII", data, sec)
assert name.rstrip(b"\0") == b".text" and va == rptr, (name, va, rptr)
text = data[rptr : rptr + rsize]

for arg in sys.argv[2:]:
    target = int(arg, 16)
    needle = struct.pack("<I", target)
    hits = []
    start = 0
    while (i := text.find(needle, start)) != -1:
        hits.append(i)
        start = i + 1
    print(f"{target:#010x}: {len(hits)} hit(s)")
    for i in hits[:40]:
        before = text[max(0, i - 3) : i].hex(" ")
        print(f"  {BASE + va + i:#010x}  [{before}] {needle.hex(' ')}")
