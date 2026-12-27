"""musl-heap.py PID: what musl's allocator (mallocng, x86-64) holds: per size class the groups, their slots in use, and resident pages."""
import re, struct, sys, collections
pid = int(sys.argv[1])
SC = [1,2,3,4,5,6,7,8,9,10,12,15,18,20,25,31,36,42,50,63,72,84,102,127,146,170,204,255,292,340,409,511,584,682,818,1023,1169,1364,1637,2047,2340,2730,3276,4095,4680,5460,6552,8191]
mem = open(f'/proc/{pid}/mem', 'rb', 0); pm = open(f'/proc/{pid}/pagemap', 'rb', 0)
def rd(a, n): mem.seek(a); return mem.read(n)
def q(a): return struct.unpack('Q', rd(a, 8))[0]
def res(p):
    pm.seek(p // 4096 * 8); v = struct.unpack('Q', pm.read(8))[0]; return v >> 63 & 1 and not v >> 61 & 1
def find():
    """The allocator's state lies in the program's own writable pages; a stripped binary does not say where. It begins with
    a secret that every page of its records begins with, too, and points to the first of them 56 bytes on."""
    exe = None
    for l in open(f'/proc/{pid}/maps'):
        f = l.split(); a, b = (int(x, 16) for x in f[0].split('-'))
        if len(f) > 5 and f[5].startswith('/'): exe = b
        elif exe != a or len(f) > 5: continue
        if 'w' not in f[1]: exe = b if exe == a else exe; continue
        exe = b; d = rd(a, b - a)
        for o in range(0, len(d) - 71, 8):
            v, h = struct.unpack_from('Q', d, o)[0], struct.unpack_from('Q', d, o + 56)[0]
            if v and h and h % 4096 == 0 and h < 1 << 47:
                try:
                    if q(h) == v and 0 < struct.unpack('i', rd(h + 16, 4))[0] <= 101 and (q(h + 8) == 0 or q(q(h + 8)) == v): return a + o
                except (OSError, struct.error): pass
    raise SystemExit('no mallocng found: is it a static musl build?')
ctx = rd(find(), 64)
# secret, init_done+mmap_counter, free_meta_head, avail_meta, avail_meta_count, avail_meta_area_count, meta_alloc_shift, head
head = struct.unpack_from('Q', ctx, 56)[0]; groups = []; area = head; secret = struct.unpack_from('Q', ctx, 0)[0]; n = 0
while area:
    check, nxt, slots = struct.unpack('QQi', rd(area, 20)); assert check == secret, (hex(area), n); n += 1
    b = rd(area + 24, slots * 40)
    for i in range(slots):
        prev, nx, g, av, fr, w = struct.unpack_from('QQQIIQ', b, i * 40)
        if g and w: groups.append(dict(at=g, last=w & 31, freeable=w >> 5 & 1, cls=w >> 6 & 63, pages=w >> 12, free=av | fr, meta=area + 24 + i * 40))
    area = nxt
pages = {}; by = collections.defaultdict(lambda: [0, 0, 0, 0]); total = 0; rows = []
for g in groups:
    cls = g['cls']; size = SC[cls] * 16 if cls < 48 else g['pages'] * 4096 - 16; n = g['last'] + 1; used = n - bin(g['free'] & ((1 << n) - 1)).count('1')
    end = g['at'] + 16 + size * n; r = sum(4 for p in range(g['at'] & ~4095, end, 4096) if res(p)); rows.append((g['pages'], size, n, used, r, g['at']))
print(f'{len(groups)} groups, mapped {sum(r[0] for r in rows) * 4} KB, resident in mapped groups {sum(r[4] for r in rows if r[0])} KB, bytes in slots in use {sum(r[1] * r[3] for r in rows if r[1])}')
print('size: groups of its own, nested, slots, in use, resident KB (nested ones count within their parent, too)')
agg = collections.defaultdict(lambda: [0] * 5)
for p, s, n, u, r, _ in rows: a = agg[s]; a[0 if p else 1] += 1; a[2] += n; a[3] += u; a[4] += r
for s, a in sorted(agg.items()): print(f'{s:7}: {a[0]:3} {a[1]:3} {a[2]:5} {a[3]:5} {a[4]:6}')
print('mapped groups, largest first: slot size x slots, in use, resident KB')
for p, s, n, u, r, at in sorted(rows, key=lambda x: -x[4])[:14]:
    if p: print(f'  {at:x} {s}x{n} in use {u}, {r} KB of {p * 4}')
