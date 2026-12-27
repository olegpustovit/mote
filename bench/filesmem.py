"""Does the memory of an app that takes and serves files level off? The mix of longsoak.py for the files example, plus
ranges, as fast as it goes, in rounds; after each round the private memory once the app is quiet, by mapping.
filesmem.py BINARY [ROUNDS] [REQUESTS PER ROUND] [DIRECTORY FOR THE FILES]. Without the last one they go to memory."""
import hashlib, os, random, re, shutil, socket, struct, subprocess, sys, tempfile, time
from multiprocessing import Pool
CLIENTS = 6; SETTLE = 3

def client(a):
    port, seed, n = a; rnd = random.Random(seed); done = dict(up=0, cut=0, down=0, part=0, left=0); s = None; junk = os.urandom(9 << 20)
    def dial():
        s = socket.create_connection(('127.0.0.1', port), 30); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1); return s
    def head():
        b = b''
        while b'\r\n\r\n' not in b:
            got = s.recv(65536); assert got, 'closed'; b += got
        h, rest = b.split(b'\r\n\r\n', 1); return int(h[9:12]), int(re.search(rb'content-length: (\d+)', h.lower())[1]), rest
    def body(length, rest):
        got = bytearray(rest)
        while len(got) < length:
            b = s.recv(1 << 18); assert b, 'cut short'; got += b
        return bytes(got)
    while n > 0:
        s = s or dial(); name = f'f{rnd.randrange(40)}'
        size = rnd.choice([0, 1000, 70000] * 3 + [rnd.randrange(8 << 20)]); at = rnd.randrange(1 << 20); data = junk[at:at + size]
        ask = f'PUT /files/{name} HTTP/1.1\r\nhost: x\r\ncontent-length: {size}\r\n\r\n'.encode(); n -= 1
        if size and rnd.random() < .3:
            s.sendall(ask + data[:rnd.randrange(size)]); s.close(); s = None; done['cut'] += 1; continue
        s.sendall(ask + data); st, length, rest = head(); got = body(length, rest); done['up'] += 1
        assert st == 200 and got == f'{size} {hashlib.sha256(data).hexdigest()}'.encode(), (st, got)
        if rnd.random() < .2: continue
        n -= 1; part = rnd.random() < .25
        s.sendall(f'GET /files/{name} HTTP/1.1\r\nhost: x\r\n{"range: bytes=" + str(rnd.randrange(1 << 16)) + "-" if part else ""}{chr(13) + chr(10) if part else ""}\r\n'.encode())
        st, length, rest = head(); assert st in (200, 206, 416), st
        if rnd.random() < .2: s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0)); s.close(); s = None; done['left'] += 1; continue
        body(length, rest); done['part' if part else 'down'] += 1
    if s: s.close()
    return done

def memory(pid):
    """Private dirty KB: main heap, arenas of threads, the rest of the anonymous memory, files."""
    heap = other = file = 0; arenas = []; kind = None
    for l in open(f'/proc/{pid}/smaps'):
        m = re.match(r'([0-9a-f]+)-([0-9a-f]+) (\S+) \S+ \S+ \S+ *(.*)', l)
        if m: name = m[4].strip(); kind = 'heap' if name == '[heap]' else 'file' if name.startswith('/') else 'arena' if not name and int(m[1], 16) % (64 << 20) == 0 else 'other'
        elif l.startswith('Private_Dirty:'):
            kb = int(l.split()[1])
            if kind == 'heap': heap += kb
            elif kind == 'file': file += kb
            elif kind == 'other': other += kb
            elif kb: arenas.append(kb)
    return heap + other + file + sum(arenas), heap, arenas, other, file

if __name__ == '__main__':
    B = os.path.abspath(sys.argv[1]); ROUNDS = int(sys.argv[2]) if len(sys.argv) > 2 else 60; N = int(sys.argv[3]) if len(sys.argv) > 3 else 6000
    where = tempfile.mkdtemp(prefix='filesmem-', dir=sys.argv[4] if len(sys.argv) > 4 else '/dev/shm')
    with socket.socket() as f: f.bind(('127.0.0.1', 0)); port = f.getsockname()[1]
    # A large environment would add pages to the stack.
    app = subprocess.Popen([B, f'127.0.0.1:{port}', where], env={k: v for k, v in os.environ.items() if k.startswith(('GLIBC_', 'MALLOC_', 'FILES_'))}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    def quiet():
        """Every connection closed and every thread but one ended, and then a while."""
        end = time.time() + 60; since = None
        while time.time() < end:
            calm = len(os.listdir(f'/proc/{app.pid}/task')) == 1 and len(os.listdir(f'/proc/{app.pid}/fd')) <= 9
            since = (since or time.time()) if calm else None
            if since and time.time() - since >= SETTLE: return
            time.sleep(.1)
        raise SystemExit('never quiet')
    try:
        for _ in range(100):
            try: socket.create_connection(('127.0.0.1', port)).close(); break
            except OSError: time.sleep(.05)
        quiet()
        print(f'{"round":>5} {"requests":>8} {"KB":>5} {"heap":>5} {"arenas":>6} {"other":>5} {"file":>4}  each arena'); total = dict(up=0, cut=0, down=0, part=0, left=0); seen = []
        def show(i):
            all_, heap, arenas, other, file = memory(app.pid); seen.append((sum(total.values()), all_))
            print(f'{i:5} {sum(total.values()):8} {all_:5} {heap:5} {sum(arenas):6} {other:5} {file:4}  {arenas}', flush=True)
        show(0); begun = time.time()
        with Pool(CLIENTS) as pool:
            for i in range(1, ROUNDS + 1):
                for d in pool.map(client, [(port, i * 100 + c, N // CLIENTS) for c in range(CLIENTS)], 1):
                    for k, v in d.items(): total[k] += v
                quiet(); show(i)
        print(f'{time.time() - begun:.0f} s:', ', '.join(f'{v} {k}' for k, v in total.items()))
        # The slope of the later half, by least squares, beside its mean and spread.
        half = seen[len(seen) // 2:]; mx = sum(x for x, _ in half) / len(half); my = sum(y for _, y in half) / len(half)
        slope = sum((x - mx) * (y - my) for x, y in half) / (sum((x - mx) ** 2 for x, _ in half) or 1)
        print(f'later half: mean {my:.0f} KB, {min(y for _, y in half)} to {max(y for _, y in half)}, {slope * 1e5:+.0f} KB per 100,000 requests')
    finally: app.kill(); app.wait(); shutil.rmtree(where)
