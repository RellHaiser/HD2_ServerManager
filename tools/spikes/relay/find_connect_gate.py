import struct, sys, re

def secs(d):
    pe = struct.unpack_from('<I', d, 0x3c)[0]
    n = struct.unpack_from('<H', d, pe + 6)[0]
    opt = struct.unpack_from('<H', d, pe + 20)[0]
    base = struct.unpack_from('<I', d, pe + 24 + 28)[0]
    s = [struct.unpack_from('<8sIIII', d, pe + 24 + opt + 40 * i) for i in range(n)]
    return base, s

def va2off(base, s, va):
    for _, _, v, rs, ro in s:
        if v <= va - base < v + rs:
            return ro + (va - base - v)
    return None
def off2va(base, s, off):
    for _, _, v, rs, ro in s:
        if ro <= off < ro + rs:
            return base + v + (off - ro)
    return None

# gate: cmp [reg+0x174],1 ; jnz rel32   (83 B8/B9/BA 74 01 00 00 01  0F 85 rel32)
pat = re.compile(rb'\x83[\xb8\xb9\xba]\x74\x01\x00\x00\x01\x0f\x85(....)', re.S)
KEYM1 = bytes.fromhex('c7440f70ffffffff')  # mov [edi+ecx+0x70],-1

for path in sys.argv[1:]:
    d = open(path, 'rb').read()
    base, s = secs(d)
    print('==', path)
    for m in pat.finditer(d):
        cmp_off = m.start()
        jnz_off = cmp_off + 7
        rel = struct.unpack('<i', m.group(1))[0]
        jnz_end_va = off2va(base, s, jnz_off + 6)
        if jnz_end_va is None:
            continue
        target_va = jnz_end_va + rel
        toff = va2off(base, s, target_va)
        near = d[toff:toff + 24] if toff is not None else b''
        is_gate = KEYM1 in near
        print(f"  cmp@{off2va(base,s,cmp_off):#x} jnz@{off2va(base,s,jnz_off):#x} -> {target_va:#x}  keyQuery=-1 at target: {is_gate}  jnz_bytes={d[jnz_off:jnz_off+2].hex()} disp={d[jnz_off+2:jnz_off+6].hex()}")
