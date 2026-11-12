"""Locate the player-record vector in an HD2 dedicated server build, without a disassembler (spike S4,
docs/03-spike-s4-player-table.md).

Follows the same path as the `listplayers` console command:
  1. the "%d. %s" format string (.rdata or .data);
  2. the single `push <that string>` in .text (the listplayers case of the console processor);
  3. walking back from it, `mov ecx, <global>` + `call <thunk>` whose target is the lock function
     (EnterCriticalSection(this+X); return this+Y), giving the global object and the vector offset Y;
  4. the 196-byte record size in the loop: an immediate 0xC4 (the step) and 0x5397829D (the compiler's
     multiply-by-reciprocal for "/ 196", the element count).
Then prints the begin/end pointer addresses (vector + 4, + 8). Assumes the 32-bit image base 0x400000.

usage: locate_player_table.py <exe>
"""
import re
import struct
import sys

BASE = 0x400000
data = open(sys.argv[1], "rb").read()
pe = struct.unpack_from("<I", data, 0x3C)[0]
nsec = struct.unpack_from("<H", data, pe + 6)[0]
opt_size = struct.unpack_from("<H", data, pe + 20)[0]
sections = {}
for i in range(nsec):
    name, vsize, va, rsize, rptr = struct.unpack_from("<8sIIII", data, pe + 24 + opt_size + 40 * i)
    sections[name.rstrip(b"\0").decode()] = (va, vsize, rptr, rsize)


def va_to_off(va):
    rva = va - BASE
    for sva, _, rptr, rsize in sections.values():
        if sva <= rva < sva + rsize:
            return rva - sva + rptr
    raise ValueError(hex(va))


def off_to_va(off, section):
    sva, _, rptr, _ = sections[section]
    return BASE + sva + off - rptr


def follow(va):
    """Follows `jmp rel32` thunks."""
    while True:
        o = va_to_off(va)
        if data[o] != 0xE9:
            return va
        va = va + 5 + struct.unpack_from("<i", data, o + 1)[0]


fmt_va = None
for section in (".rdata", ".data"):
    _, _, rptr, rsize = sections[section]
    at = data[rptr : rptr + rsize].find(b"\0%d. %s\0")
    if at >= 0:
        fmt_va = off_to_va(rptr + at + 1, section)
        break
assert fmt_va, "format string not found"
print(f'"%d. %s" at {fmt_va:#x}')

tva, _, trptr, trsize = sections[".text"]
text = data[trptr : trptr + trsize]
pushes = [m.start() for m in re.finditer(re.escape(b"\x68" + struct.pack("<I", fmt_va)), text)]
assert len(pushes) == 1, f"expected one push, found {len(pushes)}"
push_va = off_to_va(trptr + pushes[0], ".text")
print(f"listplayers prints at {push_va:#x}")

# Walk back up to 0x100 bytes for `mov ecx, imm32 ; call rel32` (b9 xx xx xx xx e8 xx xx xx xx).
window_start = pushes[0] - 0x100
window = text[window_start : pushes[0]]
best = None
for m in re.finditer(rb"\xb9(.{4})\xe8(.{4})", window, re.S):
    obj = struct.unpack("<I", m.group(1))[0]
    call_va = off_to_va(trptr + window_start + m.start() + 5, ".text")
    target = follow(call_va + 5 + struct.unpack("<i", m.group(2))[0])
    best = (obj, call_va, target, window_start + m.start())
assert best, "no mov ecx/call before the push"
obj, call_va, target, call_off = best
print(f"lock call at {call_va:#x}: this = {obj:#x}, function {target:#x}")

# The lock function: push esi; mov esi, ecx; lea eax, [esi+X]; push eax; call [EnterCriticalSection];
# lea eax, [esi+Y]; pop esi; ret.  Pull X and Y out of its two `lea` instructions.
body = data[va_to_off(target) : va_to_off(target) + 0x30]
leas = [struct.unpack("<I", m.group(1))[0] for m in re.finditer(rb"\x8d[\x80-\x87\x86](.{4})", body, re.S)]
print(f"lock function lea displacements: {[hex(x) for x in leas]}")
lock_off, vector_off = leas[0], leas[-1]

# Record stride used by the loop between the lock call and the print.
loop = text[call_off : pushes[0] + 0x80]
step = loop.find(struct.pack("<I", 0xC4)) >= 0
divide = loop.find(struct.pack("<I", 0x5397829D)) >= 0
print(f"196-byte records: step 0xC4 {'found' if step else 'MISSING'}, "
      f"count / 196 {'found' if divide else 'MISSING'}")

vector = obj + vector_off
print(f"critical section at this+{lock_off:#x}; vector at this+{vector_off:#x} = {vector:#x}")
print(f"begin pointer at {vector + 4:#x} (rva {vector + 4 - BASE:#x}), end pointer at {vector + 8:#x} "
      f"(rva {vector + 8 - BASE:#x})")
