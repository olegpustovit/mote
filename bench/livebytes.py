"""Does the live heap of a quiet app rise, or only the memory its allocator keeps? One kind of work alone, in rounds with a
quiet while in between, then live bytes (mote::count::bytes), private memory and the largest mappings.
livebytes.py KIND BINARY [ROUNDS] [ROUNDS PER READING]. Binaries built with the count feature: notes for the kinds of NOTES,
which need MOTE_DB, a database of their own, and the files example for those of FILES. MIX does all of either."""
import json, os, random, re, shutil, socket, struct, subprocess, sys, tempfile, threading, time

def conn():
    s = socket.create_connection(('127.0.0.1', port), 30); s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1); return s
def ask(s, method, path, body=b'', more=''):
    s.sendall(f'{method} {path} HTTP/1.1\r\nhost: x\r\n{more}content-length: {len(body)}\r\n\r\n'.encode() + body); b = b''
    while b'\r\n\r\n' not in b:
        d = s.recv(65536); assert d, 'closed'; b += d
    h, b = b.split(b'\r\n\r\n', 1); n = re.search(rb'content-length: (\d+)', h.lower())
    while not b.endswith(b'0\r\n\r\n') if n is None else len(b) < int(n[1]):
        d = s.recv(1 << 18)
        if not d: break
        b += d
    return int(h[9:12]), b
def get(s, path, want=200, more=''): r = ask(s, 'GET', path, more=more); assert r[0] == want, r; return r[1]
def at_once(n, f):
    bad = []
    def one(i):
        try: f(i)
        except Exception as e: bad.append(repr(e))
    ts = [threading.Thread(target=one, args=(i,)) for i in range(n)]; [t.start() for t in ts]; [t.join() for t in ts]; assert not bad, bad[0]
def rpc(s, method, params, want=b'"result"'):
    more = 'content-type: application/json\r\naccept: application/json, text/event-stream\r\nmcp-protocol-version: 2025-11-25\r\n'
    st, b = ask(s, 'POST', '/mcp', json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params}).encode(), more); assert st == 200 and want in b, (st, b[:300]); return b
def reset(s): s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0)); s.close()

def http():
    with conn() as s: [get(s, '/healthz') for _ in range(20)]; get(s, '/'); get(s, '/no/such', 200); get(s, '/api/none', 404)
def query():
    with conn() as s: get(s, '/api/notes/none', 404)
def lists():
    def one(_):
        with conn() as s: [get(s, '/api/notes') for _ in range(5)]
    at_once(8, one)
def write():
    with conn() as s:
        for n in (20, 500, 5000, 60_000):
            st, b = ask(s, 'POST', '/api/notes', json.dumps({'title': 'draft', 'body': 'x' * random.randrange(n)}).encode()); assert st == 201, st
            get(s, '/api/notes/' + json.loads(b)['id'])
def mcp():
    with conn() as s:
        rpc(s, 'initialize', {'protocolVersion': '2025-11-25', 'capabilities': {}, 'clientInfo': {'name': 'x', 'version': '1'}}); rpc(s, 'tools/list', {})
        for _ in range(3): rpc(s, 'tools/call', {'name': 'list_notes', 'arguments': {}})
        rpc(s, 'tools/call', {'name': 'none'}, b'Unknown tool')
def export():
    # A stream ends its connection.
    for _ in range(3):
        with conn() as s: rpc(s, 'tools/call', {'name': 'export_notes', 'arguments': {}, '_meta': {'progressToken': 1}})
    s = conn(); body = json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': 'export_notes', 'arguments': {'pause_ms': 50}, '_meta': {'progressToken': 1}}}).encode()
    s.sendall(f'POST /mcp HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\naccept: */*\r\nmcp-protocol-version: 2025-11-25\r\ncontent-length: {len(body)}\r\n\r\n'.encode() + body); s.recv(500); reset(s)
def live():
    ss = [conn() for _ in range(5)]
    for s in ss: s.sendall(b'GET /api/events HTTP/1.1\r\nhost: x\r\n\r\n'); s.recv(4096)
    with conn() as w: assert ask(w, 'POST', '/api/notes', b'{"title":"live","body":"x"}')[0] == 201
    for s in ss: s.recv(4096); reset(s)

junk = os.urandom(9 << 20)
def put(s, name, n): st, b = ask(s, 'PUT', '/files/' + name, junk[:n]); assert (st, b.split()[0]) == (200, str(n).encode()), (st, b)
def small():
    with conn() as s: put(s, 'png', random.randrange(500, 30_000)); get(s, '/files/png')
def large():
    with conn() as s: put(s, 'large', 8 << 20)
def cut():
    for n in (100, 70_000, 5 << 20): s = conn(); s.sendall(b'PUT /files/cut HTTP/1.1\r\nhost: x\r\ncontent-length: 8388608\r\n\r\n' + junk[:n]); reset(s)
def ranges():
    def one(_):
        with conn() as s:
            for _ in range(8): a = random.randrange(7 << 20); assert len(get(s, '/files/film', 206, f'range: bytes={a}-{a + (1 << 20) - 1}\r\n')) == 1 << 20
    at_once(8, one)
def whole():
    with conn() as s: assert len(get(s, '/files/film')) == 8 << 20
    s = conn(); s.sendall(b'GET /files/film HTTP/1.1\r\nhost: x\r\n\r\n'); s.recv(9999); reset(s)
def reads(query=''):
    """60 parts of 1 MB, 8 at once, each on a connection of its own."""
    turn = iter(range(60)); lock = threading.Lock()
    def one(_):
        while True:
            with lock: i = next(turn, None)
            if i is None: return
            with conn() as s: a = i % 8 << 20; assert len(get(s, '/files/film' + query, 206, f'range: bytes={a}-{a + (1 << 20) - 1}\r\n')) == 1 << 20
    at_once(8, one)
def reads2(): reads('?2')
NOTES = [http, query, lists, write, mcp, export, live]; FILES = [small, large, cut, ranges, whole]

def memory(pid):
    """Private dirty KB, and the largest mappings as name size=dirty."""
    got = []
    for l in open(f'/proc/{pid}/smaps'):
        m = re.match(r'([0-9a-f]+)-([0-9a-f]+) \S+ \S+ \S+ \S+ *(.*)', l)
        if m: at = [(int(m[2], 16) - int(m[1], 16)) >> 10, m[3].strip().split('/')[-1] or 'anon']
        elif l.startswith('Private_Dirty:') and int(l.split()[1]): got.append((int(l.split()[1]), *at))
    return sum(g[0] for g in got), len(got), ', '.join(f'{name} {size}K={kb}' for kb, size, name in sorted(got, reverse=True)[:4])

if __name__ == '__main__':
    kind, binary = sys.argv[1], os.path.abspath(sys.argv[2]); rounds, every = (int(sys.argv[i]) if len(sys.argv) > i else d for i, d in ((3, 1000), (4, 50)))
    files = 'notes' not in os.path.basename(binary); work = (FILES if files else NOTES) if kind == 'MIX' else [globals()[k] for k in kind.split(',')]
    with socket.socket() as f: f.bind(('127.0.0.1', 0)); port = f.getsockname()[1]
    pause = float(os.environ.get('PAUSE', 1.5)); env = {k: v for k, v in os.environ.items() if k.startswith('APP_')}; args = [binary]; where = None
    if files: where = tempfile.mkdtemp(prefix='livebytes-', dir='/dev/shm'); args += [f'127.0.0.1:{port}', where]
    if 'MOTE_DB' in os.environ: env = {'APP_DB_IDLE': '0.2', 'APP_LISTEN': f'127.0.0.1:{port}', 'APP_DATABASE_URL': f'postgres://postgres:lab@127.0.0.1:55432/{os.environ["MOTE_DB"]}', **env}
    app = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    def fds(): return len(os.listdir(f'/proc/{app.pid}/fd'))
    def quiet(secs):
        """No connection of a client or to the database, no second thread, and then a while."""
        end = time.time() + 60; since = None
        while time.time() < end:
            calm = fds() <= base and len(os.listdir(f'/proc/{app.pid}/task')) == 1; since = (since or time.time()) if calm else None
            if since and time.time() - since >= secs: return
            time.sleep(.05)
        raise SystemExit(f'never quiet: {fds()} descriptors, {base} at first')
    try:
        for _ in range(200):
            try: conn().close(); break
            except OSError: time.sleep(.05)
        # The database connection of the start closes, too.
        time.sleep(2); base = fds()
        if files:
            with conn() as s: put(s, 'film', 8 << 20)
        def show(i):
            quiet(3); kb, n, top = memory(app.pid)
            with conn() as s: live = int(get(s, '/debug/bytes'))
            seen.append((i, live, kb)); print(f'{i:6} {live:9} {kb:6} {n:4}  {top}', flush=True)
        seen = []; print(f'{kind} {os.path.basename(binary)}, {rounds} rounds\n{"round":>6} {"live B":>9} {"KB":>6} {"maps":>4}  largest'); show(0)
        for i in range(1, rounds + 1):
            for f in random.Random(i).sample(work, len(work)): f()
            time.sleep(pause)
            if i % every == 0 or i in (1, 5, 10, 20): show(i)
        half = seen[len(seen) // 2:]
        print(f'{kind}: later half live {min(s[1] for s in half)} to {max(s[1] for s in half)} B, private {min(s[2] for s in half)} to {max(s[2] for s in half)} KB, last {half[-1][1]} B, {half[-1][2]} KB')
    finally: app.kill(); app.wait(); where and shutil.rmtree(where)
