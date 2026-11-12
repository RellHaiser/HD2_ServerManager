"""Print PE header facts (image base, characteristics, sections) for the given exes."""
import struct
import sys

for path in sys.argv[1:]:
    data = open(path, "rb").read()
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    machine, nsec, stamp = struct.unpack_from("<HHI", data, pe + 4)
    opt_size, chars = struct.unpack_from("<HH", data, pe + 20)
    opt = pe + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    entry = struct.unpack_from("<I", data, opt + 16)[0]
    base = struct.unpack_from("<I", data, opt + 28)[0]
    dllchars = struct.unpack_from("<H", data, opt + 70)[0]
    checksum = struct.unpack_from("<I", data, opt + 64)[0]
    print(f"{path}\n  machine {machine:#x} magic {magic:#x} timestamp {stamp:#x} chars {chars:#06x} "
          f"(LAA {bool(chars & 0x20)}) dllchars {dllchars:#06x} (dynamic base {bool(dllchars & 0x40)})")
    print(f"  image base {base:#x} entry rva {entry:#x} checksum {checksum:#x}")
    sec = opt + opt_size
    for i in range(nsec):
        name, vsize, va, rsize, rptr = struct.unpack_from("<8sIIII", data, sec + 40 * i)
        flags = struct.unpack_from("<I", data, sec + 40 * i + 36)[0]
        print(f"  {name.rstrip(b'\0').decode(errors='replace'):<8} va {va:#09x} vsize {vsize:#09x} "
              f"raw {rptr:#09x}+{rsize:#09x} flags {flags:#010x}")
