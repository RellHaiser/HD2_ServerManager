"""Compare functions between two builds, ignoring only what relocation moves.

Masks (a) every 4-byte field the PE base-relocation table lists (absolute addresses: globals, strings,
jump tables) and (b) the rel32 of `call`/`jmp` (e8/e9) instructions. Anything else that differs is a real
code difference and is printed.

usage: same_code.py <exe A> <exe B> <va A>:<va B>:<length> [...]
"""
import struct
import sys

BASE = 0x400000


def load(path):
    data = open(path, "rb").read()
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    nsec = struct.unpack_from("<H", data, pe + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe + 20)[0]
    opt = pe + 24
    sections = []
    for i in range(nsec):
        _, vsize, va, rsize, rptr = struct.unpack_from("<8sIIII", data, opt + opt_size + 40 * i)
        sections.append((va, max(vsize, rsize), rptr))

    def off(rva):
        for sva, size, rptr in sections:
            if sva <= rva < sva + size:
                return rva - sva + rptr
        raise ValueError(hex(rva))

    reloc_rva, reloc_size = struct.unpack_from("<II", data, opt + 96 + 8 * 5)
    fixups = set()
    pos, end = off(reloc_rva), off(reloc_rva) + reloc_size
    while pos < end:
        page, block = struct.unpack_from("<II", data, pos)
        if block == 0:
            break
        for k in range((block - 8) // 2):
            entry = struct.unpack_from("<H", data, pos + 8 + 2 * k)[0]
            if entry >> 12 == 3:  # IMAGE_REL_BASED_HIGHLOW
                fixups.add(BASE + page + (entry & 0xFFF))
        pos += block
    return data, off, fixups


def masked(build, va, length):
    data, off, fixups = build
    code = bytearray(data[off(va - BASE) : off(va - BASE) + length])
    for i in range(length):
        if va + i in fixups:
            code[i : i + 4] = b"\xAA" * 4
    i = 0
    while i < length - 4:
        if code[i] in (0xE8, 0xE9) and code[i + 1 : i + 5] != b"\xAA" * 4:
            code[i + 1 : i + 5] = b"\xBB" * 4
            i += 5
        else:
            i += 1
    return bytes(code)


a, b = load(sys.argv[1]), load(sys.argv[2])
for spec in sys.argv[3:]:
    va_a, va_b, length = (int(x, 16) for x in spec.split(":"))
    ca, cb = masked(a, va_a, length), masked(b, va_b, length)
    diffs = [i for i in range(length) if ca[i] != cb[i]]
    verdict = "same code" if not diffs else f"{len(diffs)} differing bytes"
    print(f"{va_a:#x} vs {va_b:#x} ({length} bytes): {verdict}")
    for i in diffs[:12]:
        print(f"    +{i:#x}: {ca[max(0, i - 4):i + 6].hex(' ')} | {cb[max(0, i - 4):i + 6].hex(' ')}")
