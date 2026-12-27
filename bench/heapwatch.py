"""Beside a soak: when an app is quiet (few descriptors), notes which mappings hold its private memory and copies those pages.
heapwatch.py OUT HOURS [CWD-PREFIX]. Only reads; touches only pages that are already resident."""
import glob, os, re, struct, sys, time
out, hours = sys.argv[1], float(sys.argv[2]); root = sys.argv[3] if len(sys.argv) > 3 else os.path.expanduser('~/.cache/mote-soak/')
os.makedirs(out, exist_ok=True); P = 4096; end = time.time() + hours * 3600

def apps():
    """The oldest process of each binary: notes is started before the one that is restarted."""
    found = {}
    for d in glob.glob('/proc/[0-9]*'):
        try:
            exe = os.readlink(d + '/exe'); name = os.path.basename(exe)
            if name not in ('notes', 'files-app') or not os.readlink(d + '/cwd').startswith(root): continue
            born = int(open(d + '/stat').read().rsplit(')', 1)[1].split()[19]); found[name] = min(found.get(name, (born, d)), (born, d))
        except OSError: pass
    return {n: d for n, (_, d) in found.items()}

def maps(d):
    got = []; cur = None
    for l in open(d + '/smaps'):
        m = re.match(r'([0-9a-f]+)-([0-9a-f]+) (\S+) \S+ \S+ \S+ *(.*)', l)
        if m: cur = [int(m[1], 16), int(m[2], 16), m[3], m[4].strip().split('/')[-1] or 'anon', 0]; got.append(cur)
        elif l.startswith('Private_Dirty:'): cur[4] = int(l.split()[1])
    return [m for m in got if m[4]]

def copy(d, ms, path):
    with open(d + '/pagemap', 'rb', 0) as pm, open(d + '/mem', 'rb', 0) as mem, open(path, 'wb') as f:
        for a, b, perm, name, kb in ms:
            if name.startswith('[v'): continue
            for p in range(a, b, P):
                pm.seek(p // P * 8); e = struct.unpack('Q', pm.read(8))[0]
                if e >> 63 & 1 and not e >> 61 & 1:
                    mem.seek(p); f.write(struct.pack('<Q', p) + mem.read(P))

quiet = {}
while time.time() < end:
    for name, d in apps().items():
        try:
            fds = len(os.listdir(d + '/fd'))
            if fds > 9: quiet.pop(name, None); continue
            since, stamp = quiet.setdefault(name, (time.time(), time.strftime('%m%dT%H%M')))
            # The pool closes after 10 s and memory goes back a second later. The window is 16 s.
            if not 12 <= time.time() - since <= 40 or os.path.exists(f'{out}/{stamp}-{name}.pages'): continue
            ms = maps(d); copy(d, ms, f'{out}/{stamp}-{name}.pages')
            line = f"{stamp} {name} pid {d[6:]} fds {fds} total {sum(m[4] for m in ms)} KB: " + ', '.join(f'{m[3]} {m[2]} {m[0]:x}+{(m[1]-m[0])//1024}K={m[4]}' for m in ms)
            print(line, flush=True); open(out + '/log.txt', 'a').write(line + '\n')
        except OSError as e: print(name, e, flush=True)
    time.sleep(1)
