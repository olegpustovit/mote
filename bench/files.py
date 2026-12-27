"""Uploads, forms, downloads and relays under every failure we could think of, against crates/mote-files/examples/files.rs.
Started by torture.py; also runs alone. Needs a systemd user session (memory per cgroup) and user namespaces (a full disk)."""
import hashlib, http.server, os, random, resource, shutil, signal, socket, subprocess, sys, tempfile, threading, time
from filesmem import memory
from soak import Shelf
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
P = int(os.environ.get('MOTE_PORT', '9900')) + 20; UP = P + 1; BIN = os.environ.get('MOTE_FILES_BIN', ROOT + '/target/release/examples/files')
failures = []
def check(name, ok, info=''):
    print(('PASS ' if ok else 'FAIL ') + name, info, flush=True)
    if not ok: failures.append(name)
def conn(port=P):
    s = socket.create_connection(('127.0.0.1', port)); s.settimeout(15); return s
def put(path, n=None, more=''): return f'PUT {path} HTTP/1.1\r\nhost: x\r\n{more}{"transfer-encoding: chunked" if n is None else f"content-length: {n}"}\r\n\r\n'.encode()
def get(path, more=''): return f'GET {path} HTTP/1.1\r\nhost: x\r\n{more}\r\n'.encode()
def reply(s):
    b = b''
    while b'\r\n\r\n' not in b:
        d = s.recv(65536)
        if not d: raise EOFError(repr(b))
        b += d
    h, b = b.split(b'\r\n\r\n', 1); n = int(h.lower().split(b'content-length: ')[1].split(b'\r\n')[0]) if b'content-length: ' in h.lower() else None
    while n is None or len(b) < n:
        d = s.recv(65536)
        if not d: break
        b += d
    return int(h[9:12]), b
def one(raw, *body):
    with conn() as s:
        s.sendall(raw)
        for b in body: s.sendall(b)
        try: return reply(s)
        except (OSError, EOFError) as e: return 0, repr(e).encode()
def size(raw, out):
    n = 0
    with conn() as s:
        s.sendall(raw.replace(b'\r\n\r\n', b'\r\nconnection: close\r\n\r\n'))
        while k := len(s.recv(1 << 20)): n += k
    out.append(n)
def closed(s):
    try: return s.recv(1) == b''
    except ConnectionResetError: return True

class App:
    """The server in a cgroup of its own."""
    def __init__(self, d, before=None, **env):
        self.d = d; self.unit = f'mote-files-{os.getpid()}-{time.monotonic_ns()}'
        cmd = [BIN, f'127.0.0.1:{P}', d, str(UP)]
        if before: cmd = [*before, *cmd]
        self.p = subprocess.Popen(['systemd-run', '--user', '--quiet', '--scope', '--collect', '--unit', self.unit, *cmd], env={**os.environ, **env}, stderr=subprocess.DEVNULL)
        for _ in range(500):
            try: conn().close(); break
            except OSError: time.sleep(.01)
        self.pid = self.p.pid
    def cg(self):
        path = open(f'/proc/{self.pid}/cgroup').read().strip().split('::')[1]; m = dict(l.split() for l in open(f'/sys/fs/cgroup{path}/memory.stat')); return {k: int(m[k]) >> 10 for k in ('anon', 'sock', 'kernel')}
    def fds(self): return len(os.listdir(f'/proc/{self.pid}/fd'))
    def threads(self): return len(os.listdir(f'/proc/{self.pid}/task'))
    def settle(self, fds, secs=8):
        end = time.time() + secs
        while time.time() < end and self.fds() > fds: time.sleep(.05)
        return self.fds()
    def names(self): return sorted(os.listdir(self.d))
    def stop(self, sig=signal.SIGTERM):
        if self.p.poll() is None: self.p.send_signal(sig)
        return self.p.wait(10)
class Health(threading.Thread):
    """Times /healthz on new connections until stopped."""
    def __init__(self): super().__init__(daemon=True); self.ms, self.bad, self.done = [], 0, False; self.start()
    def run(self):
        while not self.done:
            t = time.perf_counter(); st = one(get('/healthz'))[0]; self.ms.append((time.perf_counter() - t) * 1000); self.bad += st != 200; time.sleep(.003)
    def stop(self): self.done = True; self.join(); self.ms.sort(); return self
    def ok(self, worst): return not self.bad and self.ms[-1] < worst
    def __str__(self): return f'healthz n={len(self.ms)} p50={self.ms[len(self.ms)//2]:.2f} p99={self.ms[len(self.ms)*99//100]:.2f} max={self.ms[-1]:.1f} ms' + (f' {self.bad} failed' if self.bad else '')

got = []
class Service(http.server.BaseHTTPRequestHandler):
    """The storage service behind the relay."""
    protocol_version = 'HTTP/1.1'
    def log_message(self, *a): pass
    def do_PUT(self):
        if self.path == '/refuse': self.rfile.read(1000); self.send_response(403); self.send_header('content-length', '2'); self.end_headers(); self.wfile.write(b'no'); self.close_connection = True; return
        if self.path == '/die': self.rfile.read(1000); self.connection.close(); self.close_connection = True; return
        if self.path == '/die-late': self.rfile.read(int(self.headers['content-length']) - 1); self.close_connection = True; return
        if self.path == '/stall': got.append('stalled'); time.sleep(3); self.close_connection = True; return
        n = self.headers['content-length']; h = hashlib.sha256(); size = 0; whole = False
        try:
            if n is not None:
                while size < int(n) and (b := self.rfile.read(min(65536, int(n) - size))): h.update(b); size += len(b)
                whole = size == int(n)
            else:
                while True:
                    k = int(self.rfile.readline().strip() or b'-1', 16)
                    if k < 0: break
                    h.update(self.rfile.read(k)); size += k; self.rfile.readline()
                    if k == 0: whole = True; break
        except (OSError, ValueError): pass
        got.append((whole, size, h.hexdigest()))
        if whole: b = h.hexdigest().encode(); self.send_response(201); self.send_header('content-length', str(len(b))); self.end_headers(); self.wfile.write(b)
        self.close_connection = True
    def do_GET(self):
        n = 200 << 20 if self.path == '/endless' else 3_000_000; piece = PATTERN[:1 << 16]
        self.send_response(200); self.send_header('content-length', str(n)); self.end_headers()
        try:
            for at in range(0, n, 1 << 16): self.wfile.write(piece[:min(1 << 16, n - at)])
            got.append('sent')
        except OSError: got.append('cut')
class Server(http.server.ThreadingHTTPServer): daemon_threads = True; request_queue_size = 512
PATTERN = random.Random(1).randbytes(4 << 20)
sha = lambda b: hashlib.sha256(b).hexdigest()
def chunks(b, n): return b''.join(b'%x\r\n' % len(b[i:i+n]) + b[i:i+n] + b'\r\n' for i in range(0, len(b), n)) + b'0\r\n\r\n'
def wait(f, secs=5):
    end = time.time() + secs
    while time.time() < end:
        if f(): return True
        time.sleep(.02)
    return False

def main(d):
    a = App(d, FILES_PACE_MS='1500'); one(get('/healthz')); time.sleep(1.5); fds = a.fds(); fresh = a.cg()
    # A client that takes nothing: looked at again at the end.
    open(d + '/large', 'wb').truncate(300 << 20)
    idle = socket.socket(); idle.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096); idle.connect(('127.0.0.1', P)); idle.sendall(get('/files/large')); idle_since = time.time()

    data = PATTERN + b'end'
    st, b = one(put('/files/a', len(data)), data); check('upload: whole, hashed, under its name', st == 200 and b == f'{len(data)} {sha(data)}'.encode() and open(d + '/a', 'rb').read() == data, st)
    st, b = one(put('/files/b'), chunks(data, 10_007)); check('chunked upload', st == 200 and sha(data).encode() in b, st)
    check('download gives the same bytes', one(get('/files/a'))[1] == data)
    open(d + '/hello', 'wb').write(b'hello')
    st, b = one(get('/files/a', 'range: bytes=4000000-\r\n')); check('range', st == 206 and b == data[4000000:], st)
    with conn() as s:
        s.sendall(put('/files/p', 5) + b'hello' + get('/files/hello') + get('/healthz')); b = b''; s.settimeout(1)
        try:
            while more := s.recv(1 << 20): b += more
        except TimeoutError: pass
    check('upload, download and check in one pipeline', b.count(b'HTTP/1.1 200') == 3 and b.endswith(b'\r\n\r\nok') and b'\r\n\r\nhello' in b, b[-300:] if not b.endswith(b'ok') else '')
    for path in ('/early', '/sink'):
        for framing in (5000, None):
            with conn() as s:
                s.sendall(put(path, framing) + (b'5\r\nhello\r\nzz' if framing is None else b'abc') + (get('/healthz') * 3 if path == '/early' else b'')); st = 0
                if path == '/sink' and framing: s.shutdown(socket.SHUT_WR)
                try: st, _ = reply(s)
                except EOFError: pass
                check(f'{path} with an unfinished {"chunked" if framing is None else "sized"} body: one reply, then closed', st == (403 if path == '/early' else 400) and (s.settimeout(8) or closed(s)), st)
    with conn() as s:
        s.sendall(put('/early', 40_000_000)); st = None
        try:
            for i in range(600): s.sendall(PATTERN[:65536])
        except OSError as e: st = repr(e)
        try: st = reply(s)[0]
        except (OSError, EOFError) as e: st = repr(e)
        check('an early 403 reaches a client that sends 39 MB before it looks', st == 403, st)
    with conn() as s:
        s.sendall(put('/files/c', 5, 'expect: 100-continue\r\n')); first = s.recv(100); s.sendall(b'hello'); check('100-continue when the handler reads', first == b'HTTP/1.1 100 Continue\r\n\r\n' and reply(s)[0] == 200)
    check('no 100-continue when it does not', one(put('/early', 5, 'expect: 100-continue\r\n'))[0] == 403)
    check('too large is refused before the body', one(put('/files/c', 7 << 30, 'expect: 100-continue\r\n'))[0] == 413)
    os.remove(d + '/c')

    before = a.names()
    with conn() as s: s.sendall(put('/files/cut', 10 << 20) + PATTERN); time.sleep(.1)
    with conn() as s: s.sendall(put('/files/cut', None) + b'%x\r\n' % (10 << 20) + PATTERN); time.sleep(.1); s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b'\1\0\0\0\0\0\0\0')
    check('a cut upload leaves nothing', wait(lambda: a.settle(fds + 3, 1) <= fds + 3) and a.names() == before, a.names())
    with conn() as s:
        t = time.time(); s.sendall(put('/files/stall', 10 << 20) + PATTERN); st, _ = reply(s); took = time.time() - t; check('a stalled upload ends with 408 after its window', st == 408 and 1.4 < took < 2.5 and a.names() == before, f'{st} after {took:.1f}s')
    with conn() as s:
        t = time.time(); s.sendall(put('/files/steady', 160_000))
        for i in range(32): s.sendall(PATTERN[:5000]); time.sleep(.12)
        check('a slow but steady upload may take longer than a window', reply(s)[0] == 200, f'{time.time() - t:.1f}s')
    with conn() as s:
        t = time.time(); s.sendall(put('/slow', 30_000_000)); s.settimeout(.1); sent = 0
        try:
            while time.time() - t < 3: sent += s.send(PATTERN)
        except TimeoutError: pass
        s.settimeout(60); check('a slow handler holds its client back', sent < 8 << 20, f'{sent >> 10} KB sent')
    st = subprocess.run(['curl', '-s', '-o', '/dev/stdout', '-w', '%{http_code}', '-F', 'title=Hi there', '-F', f'f=@{d}/b;filename=../../evil"name.bin', '-F', 'e=@/dev/null', f'http://127.0.0.1:{P}/form/f'], capture_output=True, text=True).stdout
    check('a form from curl', st.endswith('200') and 'title=Hi there' in st and sha(data) in st and open(d + '/f2', 'rb').read() == data, st.replace('\n', ' | ')[:150])
    mark = b'\r\n--B'; part = b'--B\r\nContent-Disposition: form-data; name="f"; filename="x"\r\n\r\n'
    st, b = one(put('/form/x', 9).replace(b'PUT', b'POST')[:-4].replace(b'content-length: 9', b'content-length: %d\r\ncontent-type: multipart/form-data; boundary=B' % (len(part) + len(data) - 3 + 7)) + b'\r\n\r\n', part, data[:-3], mark); check('a form cut inside its last boundary is refused', st in (400, 408), st)

    # Several clients that replace one name. The reply to an upload promises its bytes only until the next one ends.
    with conn() as s:
        s.sendall(put('/files/w', len(data)) + data[:-1]); time.sleep(.1); st = [one(put('/files/w', 1000), PATTERN[:1000])[0]]; b1 = one(get('/files/w'))[1]
        with conn() as old:
            s.sendall(data[-1:]); st.append(reply(s)[0]); b2 = one(get('/files/w'))[1]
            old.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096); old.sendall(get('/files/w')); time.sleep(.1); st.append(one(put('/files/w', 5), b'hello')[0]); old.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20); b3 = reply(old)[1]
        check('the upload that ends last has the name, also if it began first', st == [200] * 3 and (b1, b2) == (PATTERN[:1000], data) and one(get('/files/w'))[1] == b'hello', st)
        check('a download under way keeps its file when that is replaced', b3 == data, len(b3))
    shelf = Shelf(); u = [shelf.begin('x', b'old')]; shelf.end(u[0]); u += [shelf.begin('x', b'slow'), shelf.begin('x', b'new')]; shelf.end(u[2]); now = time.monotonic()
    check('the check of what a download may give sees faults', [shelf.right('x', now, b) for b in (b'old', b'slow', b'new', b'ne', b'news', b'')] == [False, True, True, False, False, False] and shelf.right('x', u[2][0], b'old'))
    shelf = Shelf(); lock = threading.Lock(); rnd = random.Random(6); wrong = []; reads = []; until = time.time() + 5
    def replacer():
        while time.time() < until:
            name = rnd.choice('uvw'); body = rnd.randbytes(rnd.choice([0, 1000, 70_000, 200_000, 3_000_000]))
            with conn() as s:
                wire = put('/files/' + name, len(body)) + body; s.sendall(wire[:-1])
                with lock: mine = shelf.begin(name, body)
                s.sendall(wire[-1:]); st = reply(s)[0]; shelf.end(mine)
                asked = time.monotonic(); s.sendall(get('/files/' + name)); r, b = reply(s); reads.append(b == body)
                if (st, r) != (200, 200) or not shelf.right(name, asked, b): wrong.append((st, r, len(b)))
    ts = [threading.Thread(target=replacer) for _ in range(12)]; [x.start() for x in ts]; [x.join() for x in ts]
    check('12 clients replace 3 files: each download is one whole upload that was not yet replaced', not wrong and len(reads) > 50, f'{len(reads)} downloads, {reads.count(False)} of them of a later upload than the client\'s own; {wrong[:3]}'); [os.remove(f'{d}/{n}') for n in 'uvw']

    # Relays.
    svc = Server(('127.0.0.1', UP), Service); threading.Thread(target=svc.serve_forever, daemon=True).start()
    st, b = one(put('/relay/k', len(data)), data); check('relayed upload', st == 201 and b == sha(data).encode(), st)
    st, b = one(put('/relay/k'), chunks(data, 5000)); check('relayed chunked upload', st == 201 and b == sha(data).encode(), st)
    st, b = one(get('/relay/k')); check('relayed download', st == 200 and len(b) == 3_000_000 and b == (PATTERN[:65536] * 46)[:3_000_000], st)
    with conn() as s:
        s.sendall(put('/relay/refuse', 50_000_000))
        try:
            for i in range(200): s.sendall(PATTERN[:65536])
        except OSError: pass
        try: st, b = reply(s)
        except (OSError, EOFError) as e: st, b = repr(e), b''
        check('a refusal by the service reaches the client in the middle of its upload', (st, b) == (403, b'no'), st)
    st, _ = one(put('/relay/die', 2_000_000), data[:1_999_999]); check('a service that dies is a 502', st == 502, st)
    t = time.time(); st, _ = one(put('/relay/die-late', 2_000_000), data[:1_999_999]); t = time.time() - t; check('...also while the client is silent, at once', st == 502 and t < 1, f'{st} after {t:.2f}s')
    got.clear()
    with conn() as s: s.sendall(put('/relay/k', 10 << 20) + PATTERN); time.sleep(.1)
    check('the service sees a cut upload as cut', wait(lambda: got) and got[0][0] is False, got)
    got.clear()
    with conn() as s: s.sendall(get('/relay/endless')); s.recv(1000)
    check('a client that leaves ends the relayed download', wait(lambda: 'cut' in got), got)
    sizes = []; h = Health(); ts = [threading.Thread(target=size, args=(get('/relay/endless'), sizes)) for _ in range(4)]; t = time.time(); [x.start() for x in ts]; [x.join() for x in ts]; h.stop(); check('4 fast relays of 200 MB do not starve others', h.ok(50) and min(sizes) > 200 << 20, f'{time.time() - t:.1f}s {h}')

    # 200 at once.
    each = 5 << 20; body = (PATTERN * 2)[:each]; want = f'{each} {sha(body)}'.encode(); ok = []
    a.settle(fds + 3); time.sleep(2); base = a.cg(); peak = {k: 0 for k in base}; h = Health(); gate = threading.Barrier(201)
    def upload(i):
        with conn() as s:
            s.settimeout(120); s.sendall(put(f'/files/n{i}', each)); s.sendall(body[:100_000]); gate.wait()
            for at in range(100_000, each, 1 << 18): s.sendall(body[at:at + (1 << 18)])
            ok.append(reply(s) == (200, want))
    ts = [threading.Thread(target=upload, args=(i,)) for i in range(200)]; [x.start() for x in ts]; gate.wait(); t = time.time(); held = a.cg()
    while any(x.is_alive() for x in ts): m = a.cg(); peak = {k: max(peak[k], m[k]) for k in m}; time.sleep(.05)
    took = time.time() - t; h.stop()
    check('200 uploads of 5 MB at once, fsynced and hashed', ok == [True] * 200 and h.ok(100), f'{took:.1f}s; at the start {(held["anon"] - base["anon"]) / 200:.1f} KB each, at most {(peak["anon"] - base["anon"]) / 200:.1f} KB anonymous and {peak["sock"] / 200:.0f} KB socket memory each; {h}')
    [os.remove(f'{d}/n{i}') for i in range(200)]
    # The same, stalled.
    cs = [conn() for _ in range(200)]; [s.sendall(put('/files/z', 1 << 20) + b'x' * 1000) for s in cs]; time.sleep(.7); m = a.cg(); h = Health(); time.sleep(.5); h.stop(); check('200 stalled uploads', h.ok(30), f'{(m["anon"] - base["anon"]) / 200:.1f} KB each; {h}')
    more = [conn() for _ in range(60)]; [s.sendall(put('/files/z', 1 << 20) + b'x') for s in more]; time.sleep(.2); r = one(put('/files/z', 5), b'hello')[0]; check('beyond the limit of uploads: 503, others go on', r == 503 and one(get('/healthz'))[0] == 200, r); [s.close() for s in cs + more]
    # Slow readers.
    a.settle(fds + 3); time.sleep(3); base = a.cg()
    rs = []
    for i in range(200): s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096); s.connect(('127.0.0.1', P)); s.sendall(get('/files/large')); rs.append(s)
    time.sleep(1); m = a.cg(); h = Health(); time.sleep(.5); h.stop(); check('200 readers that take nothing', h.ok(30), f'{(m["anon"] - base["anon"]) / 200:.1f} KB anonymous, {m["sock"] / 200:.0f} KB socket memory each; {h}')
    [s.close() for s in rs]
    # Killed at random points, both ways.
    rnd = random.Random(5); names = a.names()
    def cutter():
        for _ in range(25):
            try:
                with conn() as s:
                    what = rnd.randrange(4)
                    if what == 0: s.sendall(get('/files/a' if rnd.random() < .5 else '/files/large')); s.recv(rnd.randrange(1, 500_000))
                    elif what == 1: s.sendall((put(f'/files/r', len(data)) + data)[:rnd.randrange(50, len(data))])
                    elif what == 2: s.sendall((put('/files/r') + chunks(data, 30_000))[:rnd.randrange(50, len(data))])
                    else: s.sendall((put('/relay/k', len(data)) + data)[:rnd.randrange(50, len(data))])
                    if rnd.random() < .5: s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b'\1\0\0\0\0\0\0\0')
            except OSError: pass
    h = Health(); ts = [threading.Thread(target=cutter) for _ in range(16)]; [x.start() for x in ts]; [x.join() for x in ts]; h.stop()
    check('400 connections killed at random points leave nothing', wait(lambda: a.names() == names, 3) and h.ok(100), f'{h}')

    for x in range(int(max(0, 122 - (time.time() - idle_since)))): time.sleep(1)
    n = 0
    try:
        while d2 := idle.recv(1 << 20): n += len(d2)
    except OSError: pass
    check('a reader that takes nothing is cut off within two minutes', n < 300 << 20, f'{n >> 10} KB'); idle.close()
    left = a.settle(fds); time.sleep(7); m = a.cg(); check('descriptors, threads and memory are back at the start', left <= fds and a.threads() == 1 and m['anon'] <= fresh['anon'] + 1024, f'{fds} fds, now {left}; {a.threads()} thread; anon {fresh["anon"]} KB, now {m["anon"]} KB; sock {m["sock"]} KB')

    # Shutdown and crash in the middle.
    a.stop(); a = App(d); names = a.names(); s = conn(); s.sendall(put('/files/end', 50 << 20) + PATTERN); q = conn(); q.sendall(put('/files/late', len(data)) + data[:100]); time.sleep(.2); t = time.time(); a.p.send_signal(signal.SIGTERM); time.sleep(.5); q.sendall(data[100:]); r = reply(q)[0]
    try: st = reply(s)[0]
    except (OSError, EOFError) as e: st = repr(e)
    rc = a.p.wait(10); took = time.time() - t; check('shutdown: a short upload finishes, a long one gets 503 and leaves nothing', (r, st, rc) == (200, 503, 0) and took < 4.5 and set(a.names()) == set(names) | {'late'}, f'{r} {st} exit {rc} after {took:.1f}s')
    a = App(d); names = a.names(); cs = [conn() for _ in range(20)]; [s.sendall(put(f'/files/k{i}', 50 << 20) + PATTERN[:1 << 20]) for i, s in enumerate(cs)]; time.sleep(.3); a.stop(signal.SIGKILL); check('a killed process leaves no half files', a.names() == names, len(a.names()))

    # Few descriptors, and no more to be had.
    a = App(d, before=['prlimit', '--nofile=512:512'], FILES_PACE_MS='20000'); cs = []
    for i in range(500):
        s = conn(); cs.append(s)
        try: s.sendall([put(f'/files/q{i}', 1 << 20) + b'x' * 99, get('/files/large'), b'GET /heal', get('/healthz')][i % 4])
        except OSError: pass
    # The last connections are held for a second at most, so that is how long such a rush can keep others out.
    time.sleep(1.7); h = Health(); time.sleep(1.5); h.stop(); check('500 clients of all kinds with 512 descriptors', h.ok(100), f'{a.fds()} fds; {h}'); [s.close() for s in cs]; a.stop()

def small():
    """Threads that read small files leave nothing behind once they are gone. With musl there is nothing to see."""
    d = tempfile.mkdtemp(); a = App(d); data = os.urandom(30_000); one(put('/files/a', len(data)), data); right = []
    def reader(): right.append(all(one(get('/files/a')) == (200, data) for _ in range(100)))
    ts = [threading.Thread(target=reader) for _ in range(8)]; [t.start() for t in ts]; [t.join() for t in ts]
    gone = wait(lambda: a.threads() == 1, 10); time.sleep(1.5); heaps = memory(a.pid)[2]
    check('800 small downloads leave no memory in the heaps of threads', right == [True] * 8 and gone and max(heaps, default=0) <= 16, f'{heaps} KB'); a.stop(); shutil.rmtree(d)

def slow():
    """Readers that make the server wait for room leave no timer behind for the rest of their minute."""
    d = tempfile.mkdtemp(); a = App(d); open(d + '/large', 'wb').truncate(20 << 20)
    def reader(n):
        for _ in range(n):
            with conn() as s: s.sendall(get('/files/large')); s.recv(1000); time.sleep(.003); s.recv(1 << 20)
    def readers(n): ts = [threading.Thread(target=reader, args=(n,)) for _ in range(16)]; [t.start() for t in ts]; [t.join() for t in ts]; wait(lambda: a.threads() == 1, 10); time.sleep(2.5); return memory(a.pid)[0]
    before, after = readers(20), readers(500)
    check('8000 slow downloads leave nothing for the time they could have taken', after - before <= 100, f'{before} KB after 320, now {after} KB'); a.stop(); shutil.rmtree(d)

def full():
    """A disk of 30 MB, seen only by the server."""
    d = tempfile.mkdtemp(); a = App(d, before=['unshare', '-rm', 'sh', '-c', 'mount -t tmpfs -o size=30m tmpfs "$2" && exec "$0" "$@"'], FILES_KEEP_FREE='1000000'); inside = f'/proc/{a.pid}/root{d}'
    st, _ = one(put('/files/a', 40 << 20, 'expect: 100-continue\r\n')); check('an upload larger than the disk is refused at once', st == 507, st)
    h = Health(); rs = []
    def big(i):
        with conn() as s:
            s.sendall(put(f'/files/f{i}'))
            try:
                for _ in range(10): s.sendall(b'%x\r\n' % len(PATTERN) + PATTERN + b'\r\n')
                s.sendall(b'0\r\n\r\n')
            except OSError: pass
            try: rs.append(reply(s)[0])
            except (OSError, EOFError) as e: rs.append(repr(e))
    ts = [threading.Thread(target=big, args=(i,)) for i in range(4)]; [t.start() for t in ts]; [t.join() for t in ts]; h.stop()
    check('a disk that fills up while four uploads run', rs == [507] * 4 and os.listdir(inside) == [] and h.ok(100), f'{rs} {h}')
    st = one(put('/files/a', 1000), b'x' * 1000)[0]; check('...and is usable again afterwards', st == 200 and os.listdir(inside) == ['a'], st); a.stop(); os.rmdir(d)

soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE); resource.setrlimit(resource.RLIMIT_NOFILE, (min(hard, 8192), hard))
subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-files', '--example', 'files'], cwd=ROOT, check=True)
d = tempfile.mkdtemp(prefix='mote-files-', dir=os.environ.get('MOTE_DISK', os.path.expanduser('~/.cache')))
try: main(d); small(); slow(); full()
finally: shutil.rmtree(d, ignore_errors=True); subprocess.run("systemctl --user stop 'mote-files-%d-*.scope'" % os.getpid(), shell=True, capture_output=True)
sys.exit(bool(failures))
