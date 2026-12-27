"""What notes does at its limits: too few descriptors, too many clients, slow senders, slow readers of
a live stream, a stuck PostgreSQL. After each, health checks must answer and memory, descriptors and
connections must return. Run with ulimit -Sn 8192 or more; the app gets its own limits."""
import atexit, base64, collections, concurrent.futures, contextlib, functools, http.server, json, os, resource, select, signal, socket, subprocess, sys, tempfile, threading, time, urllib.parse
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = sys.argv[1] if len(sys.argv) > 1 else ROOT + '/bench/out/notes'
NAME = os.environ.get('MOTE_DB', 'lab'); P = int(os.environ.get('MOTE_PORT', '9950')) + 7
DB = f'postgres://postgres:lab@127.0.0.1:55432/{NAME}'
PSQL = ['podman', 'exec', '-e', 'PGPASSWORD=lab', 'leanlab-pg', 'psql', '-h', '127.0.0.1', '-p', '55432', '-U', 'postgres', NAME, '-Atqc']
LOOPS = int(os.environ.get('MOTE_LOOPS', '1'))
# A supplied binary is used as-is. Build it with notes' loops feature for a multicore run.
if LOOPS > 1 and len(sys.argv) == 1:
    subprocess.run(['cargo', 'build', '--release', '-p', 'notes', '--features', 'loops'], cwd=ROOT, check=True)
    BIN = os.path.join(ROOT, os.environ.get('CARGO_TARGET_DIR', 'target'), 'release', 'notes')
failed = []
def check(name, ok, info=''):
    print(('PASS ' if ok else 'FAIL ') + name, info, flush=True)
    if not ok: failed.append(name)
def conn(size=0):
    s = socket.socket()
    if size: s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, size)
    s.settimeout(5); s.connect(('127.0.0.1', P)); return s
def ask(path, s=None, extra='', method='GET'):
    """(status, milliseconds), or the name of the error."""
    own, t = s is None, time.time()
    try:
        if own: s = conn()
        s.sendall(f'{method} {path} HTTP/1.1\r\nhost: x\r\n{extra}\r\n'.encode()); b = b''
        while b'\r\n\r\n' not in b:
            d = s.recv(65536)
            if not d: return 'closed', round(1000 * (time.time() - t))
            b += d
        return int(b[9:12]), round(1000 * (time.time() - t))
    except OSError as e: return type(e).__name__, round(1000 * (time.time() - t))
    finally:
        if own and s: s.close()
class App:
    def __init__(self, soft=1024, hard=524288, command=None, stderr=subprocess.DEVNULL, *, trace_loops=False):
        trace = {'APP_TRACE_LOOPS': '1'} if trace_loops else {}
        self.p = subprocess.Popen(command or [BIN], env={**trace, 'APP_LOOPS': str(LOOPS), 'APP_DATABASE_URL': DB, 'APP_TEST_ISSUER': f'http://127.0.0.1:{P+1}', 'APP_LISTEN': f'127.0.0.1:{P}'}, stderr=stderr, preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (soft, hard)))
        atexit.register(self.p.kill)
        for _ in range(500):
            if ask('/healthz')[0] == 200: break
            if self.p.poll() is not None: raise RuntimeError(f'app exited: {self.p.returncode}')
            time.sleep(.01)
        else: raise TimeoutError('app did not start')
        time.sleep(2.5); self.start = self.state()
    def state(self):
        d = int([l for l in open(f'/proc/{self.p.pid}/smaps_rollup') if l.startswith('Private_Dirty')][0].split()[1])
        return d, len(os.listdir(f'/proc/{self.p.pid}/fd'))
    def back(self, name, slack=128, wait=14, *, grew=False):
        # The group keeps one copy of the listener and one copy of the primary eventfd after its first growth.
        descriptors = self.start[1] + (2 if grew else 1)
        t = time.time()
        while time.time() - t < wait and (self.state()[1] > descriptors or self.state()[0] > self.start[0] + slack): time.sleep(.5)
        now = self.state(); check(f'{name}: memory and descriptors return', now[0] <= self.start[0] + slack and now[1] <= descriptors, f'{self.start} at start, {now} after {time.time() - t:.0f}s (KB, descriptors)')
    def stop(self):
        t = time.time(); self.p.send_signal(signal.SIGTERM); rc = self.p.wait(10); check('stops cleanly', rc == 0, f'{time.time() - t:.1f}s')
def healthy(name, within=100):
    got = [ask('/healthz') for _ in range(5)]; check(f'{name}: health checks answer', all(g[0] == 200 and g[1] < within for g in got), got)

def few_descriptors():
    for soft, hard, label in [(64, 64, 'a hard limit of 64 descriptors'), (1024, 524288, 'a soft limit of 1024')]:
        a = App(soft, hard); held = []
        kept = conn(); ask('/healthz', kept)
        for _ in range(200 if hard == 64 else 1500):
            try: held.append(conn())
            except OSError: break
            if hard > 64: held[-1].sendall(b'GET /api/events HTTP/1.1\r\nhost: x\r\n\r\n')
        time.sleep(1.5)
        print('   held', len(held), 'state', a.state())
        check(f'{label}: a connection from before still works', ask('/healthz', kept)[0] == 200)
        got = ask('/api/notes/n5', kept); check(f'{label}: the database is still reached', got[0] == 200, got)
        healthy(label)
        for s in held: s.close()
        time.sleep(.5); check(f'{label}: new clients are served afterwards', ask('/api/notes/n5')[0] == 200); kept.close(); a.back(label); a.stop()

def many_clients():
    a = App(8192); start = time.time(); held = []
    for i in range(5000):
        s = conn(); held.append(s)
        if i % 100 == 0: ask('/healthz', s)
        if i < 4096: s.sendall(b'GET /healthz HTTP/1.1\r\nhost: x\r\n\r\n')
    # Silent ones among the last connections are given a second.
    time.sleep(1.5); m = a.state(); print('   5,000 idle keep-alive clients opened in', round(time.time() - start, 1), 's; state', m)
    check('the process serves at most 4,096 connections', m[1] <= a.start[1] + 4096, m[1] - a.start[1])
    healthy('5,000 idle clients')
    for s in held: s.close()
    a.back('5,000 idle clients')
    held = [conn() for _ in range(5000)]
    for s in held:
        try: s.sendall(b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: 900000\r\n\r\n' + b'x' * 2000)
        except OSError: pass
    time.sleep(2.5); print('   5,000 slow senders: state', a.state()); healthy('5,000 slow senders')
    t = time.time(); held[0].settimeout(15); first = held[0].recv(100); check('a slow sender is told 408 in time', first.startswith(b'HTTP/1.1 408') and time.time() - t < 11, f'{time.time() - t:.1f}s {first[:20]}')
    for s in held: s.close()
    a.back('5,000 slow senders'); a.stop()

def slow_uploads():
    a = App(8192); held, refused = [], 0; head = b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: 900000\r\n\r\n'
    small = b'{"title":"load","body":""}'; small = b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n' % len(small) + small
    worst = most = 0; codes = {}; big = 0
    for i in range(3900):
        s = conn(); held.append(s)
        try: s.sendall(head + b'x' * 300000)
        except OSError: pass
        if i % 50: continue
        most = max(most, a.state()[0]); t = time.time()
        with conn() as w: w.sendall(small); c = w.recv(65536)[9:12].decode()
        worst = max(worst, time.time() - t); codes[c] = codes.get(c, 0) + 1
    for s in held:
        s.settimeout(.001)
        try: refused += s.recv(100).startswith(b'HTTP/1.1 503')
        except OSError: pass
    check('3,900 uploads that stop half way: memory stays small', most < 80 << 10, f'{most} KB at most, {refused} refused')
    check('small requests are served meanwhile', set(codes) == {'201'} and worst < .1, f'{codes}, slowest {1000 * worst:.0f} ms')
    for s in held: s.close()
    time.sleep(.5)
    with conn() as s: s.sendall(head + b'{"title":"load","body":"' + b'x' * (900000 - 26) + b'"}'); got = s.recv(100)[9:12]
    check('a large request is served afterwards', got == b'201', got)
    subprocess.run([*PSQL, "delete from notes where title='load'"], check=True); a.back('slow uploads', 256); a.stop()

def slow_readers():
    a = App(8192); held = [conn(4096) for _ in range(500)]
    for s in held: s.sendall(b'GET /api/events HTTP/1.1\r\nhost: x\r\n\r\n')
    time.sleep(.5); before = a.state(); writer = conn(); title = b'{"title":"load","body":""}'; worst = 0
    for i in range(1500):
        t = time.time(); writer.sendall(b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n' % len(title) + title); writer.recv(65536); worst = max(worst, time.time() - t)
    print('   500 clients that never read, 1,500 changes: from', before, 'to', a.state(), f'slowest write {1000 * worst:.0f} ms')
    check('slow readers do not grow memory', a.state()[0] - before[0] < 500 * 9, 'a buffer of 4 KB each and the task'); healthy('500 slow readers')
    for s in held: s.close()
    writer.close(); subprocess.run([*PSQL, "delete from notes where title='load'"], check=True); a.back('slow readers'); a.stop()

def slow_database():
    a = App(8192)
    for _ in range(2): stuck(a)
    a.stop()
def stuck(a):
    lock = subprocess.Popen([*PSQL, 'begin; lock notes; select pg_sleep(12); commit'], stdout=subprocess.DEVNULL); time.sleep(.8)
    held = [conn() for _ in range(2000)]; t = time.time()
    for s in held: s.sendall(b'GET /api/notes HTTP/1.1\r\nhost: x\r\n\r\n')
    time.sleep(.5); print('   2,000 requests for a locked table: state', a.state()); healthy('2,000 requests waiting for PostgreSQL')
    codes = {}
    for s in held:
        s.settimeout(15)
        try: c = s.recv(20)[9:12].decode()
        except OSError as e: c = type(e).__name__
        codes[c] = codes.get(c, 0) + 1
    check('every waiting request is answered in time', set(codes) <= {'500', '503', '200'} and time.time() - t < 14, f'{codes} in {time.time() - t:.1f}s'); lock.wait()
    time.sleep(.3); check('queries work once the lock is gone', ask('/api/notes')[0] == 200)
    for s in held: s.close()
    a.back('a stuck database', 256)

@functools.cache
def fixture_binary(static):
    target = ROOT + '/target/limits-probe'
    os.makedirs(target, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target) as work:
        manifest = os.path.join(work, 'Cargo.toml')
        def path(name): return json.dumps(os.path.relpath(ROOT + '/' + name, work))
        with open(manifest, 'w') as f:
            f.write('[package]\nname="limits-probe"\nversion="0.0.0"\nedition="2024"\n[workspace]\n')
            f.write(f'[dependencies]\nmote={{path={path("crates/mote")}, features=["upload"]}}\n')
            for crate in ('mote-auth', 'mote-pg'):
                f.write(f'[dependencies.{crate}]\npath={path("crates/" + crate)}\n')
            f.write(f'[[bin]]\nname="limits-probe"\npath={path("bench/multicore.rs")}\n')
            f.write('[profile.release]\nopt-level="s"\ncodegen-units=1\nlto="fat"\nstrip="symbols"\n')
        if static:
            # Use the same allocator as deployed notes. glibc keeps arenas from retired threads.
            triple = os.uname().machine + '-unknown-linux-musl'
            flags = '-C linker=rust-lld -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static'
            registry = os.path.expanduser('~/.cache/mote-registry')
            os.makedirs(registry, exist_ok=True)
            subprocess.run(['podman', 'run', '--rm', '-v', f'{ROOT}:/w:z', '-v', f'{registry}:/usr/local/cargo/registry:z', '-w', '/w',
                '-e', f'RUSTFLAGS={flags}', '-e', 'CARGO_BUILD_JOBS', '-e', 'CARGO_NET_OFFLINE',
                os.environ.get('MOTE_RUST_IMAGE', 'docker.io/library/rust:1-alpine'),
                'cargo', 'build', '-q', '--release', '--manifest-path', os.path.relpath(manifest, ROOT),
                '--target-dir', os.path.relpath(target, ROOT), '--target', triple], cwd=ROOT, check=True)
            return f'{target}/{triple}/release/limits-probe'
        subprocess.run(['cargo', 'build', '-q', '--manifest-path', manifest, '--target-dir', target], cwd=ROOT, check=True)
    return target + '/debug/limits-probe'


def fixture(mode=None, stderr=subprocess.DEVNULL, *, static=False, trace_loops=False):
    return App(8192, command=[fixture_binary(static), f'127.0.0.1:{P}'] + ([mode] if mode else []), stderr=stderr, trace_loops=trace_loops)


def read_response(f, started=None):
    head = f.readline()
    if not head: raise EOFError('no HTTP response')
    received = {}
    while line := f.readline():
        if line == b'\r\n': break
        name, value = line.split(b':', 1)
        received[name.lower()] = value.strip()
    size = int(received.get(b'content-length', 0))
    if started is not None:
        prefix = f.read(8)
        if prefix != b'started\n': raise ValueError(f'no start marker in slow response: {prefix!r}')
        started.set()
        return int(head[9:12]), prefix + f.read(size - len(prefix)), received
    return int(head[9:12]), f.read(size), received


def response(s, headers=False):
    with s.makefile('rb') as f: answer = read_response(f)
    return answer if headers else answer[:2]

BUSY = b'GET /busy HTTP/1.1\r\nhost: x\r\n\r\n'


def request(path, s, cookie=None, headers=False, warm=0):
    extra = f'cookie: {cookie}\r\n' if cookie else ''
    s.sendall(BUSY * warm + f'GET {path} HTTP/1.1\r\nhost: x\r\n{extra}\r\n'.encode())
    with s.makefile('rb') as f:
        for _ in range(warm): read_response(f)
        answer = read_response(f)
    return answer if headers else answer[:2]


def pipeline(s, path, count):
    s.sendall(f'GET {path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode() * count)
    with s.makefile('rb') as f:
        return [read_response(f)[:2] for _ in range(count)]


class LoopTraffic:
    def __init__(self, pid):
        self.pid = pid
        self.started = {}
        self.tick_hz = os.sysconf('SC_CLK_TCK')
        self.batches = []
        self.lock = threading.Lock()
        self.done = threading.Event()
        self.watcher = threading.Thread(target=self.watch)

    def ms(self):
        return round((time.monotonic() - self.begin) * 1000, 1)

    def sample(self):
        tasks = f'/proc/{self.pid}/task'
        try: entries = os.scandir(tasks)
        except FileNotFoundError: return  # The fixture exited. Preserve the request error.
        with entries:
            for entry in entries:
                tid = int(entry.name)
                if tid in self.started: continue
                try:
                    with open(entry.path + '/stat') as stat: fields, values = stat.read().rsplit(')', 1)
                    if tid == self.pid or fields.split('(', 1)[1] == 'mote-loop':
                        # The kernel records task start time in ticks since boot.
                        since_boot = int(values.split()[19]) / self.tick_hz
                        self.started[tid] = round((since_boot - self.boot) * 1000, 1), self.ms()
                except FileNotFoundError: pass  # The worker retired during the scan.

    def watch(self):
        while not self.done.wait(.005): self.sample()

    def __enter__(self):
        self.begin = time.monotonic()
        self.boot = time.clock_gettime(time.CLOCK_BOOTTIME)
        self.sample()
        self.watcher.start()
        return self

    def __exit__(self, *_):
        end = self.ms()
        self.done.set()
        self.watcher.join()
        self.sample()
        connections, requests, first = collections.Counter(), collections.Counter(), {}
        busy_end = 0
        for path, batch in self.batches:
            connections.update({tid for tid, _ in batch})
            for tid, seen in batch:
                requests[tid] += 1
                first[tid] = min(first.get(tid, seen), seen)
                if path == '/busy': busy_end = max(busy_end, seen)
        rows = []
        for tid in sorted(self.started.keys() | first.keys()):
            start, seen = self.started.get(tid, (None, None))
            rows.append(dict(tid=tid, start_ms=start, first_seen_ms=seen, first_answer_ms=first.get(tid),
                             connections=connections[tid], requests=requests[tid]))
        self.rows = rows
        self.busy_end = busy_end
        print('LOOP TRAFFIC ' + json.dumps(dict(busy_end_ms=busy_end, load_end_ms=end, loops=rows)), flush=True)

    def slow_starts(self):
        slow = []
        for row in self.rows:
            if row['start_ms'] is None:
                slow.append(row)
                continue
            start = max(0, row['start_ms'])
            answer = row['first_answer_ms']
            end = self.busy_end if answer is None else min(answer, self.busy_end)
            if end - start > 200: slow.append(row)
        return slow


def workers_and_stuck_logs():
    a = fixture(stderr=subprocess.PIPE, static=True, trace_loops=True)
    def batch(path, count):
        parts, seen = [], []
        try:
            with conn() as s, s.makefile('rb') as f:
                request = f'GET {path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode()
                for _ in range(count):
                    # Wait for the answer so the connection is between requests at every turn.
                    s.sendall(request)
                    status, body, headers = read_response(f)
                    seen.append((int(headers[b'x-loop-tid']), trace.ms()))
                    if status == 200: parts.append(body.split(maxsplit=1))
        finally:
            with trace.lock: trace.batches.append((path, seen))
        return parts
    try:
        # Sustain enough CPU work for each extra loop to start, alongside the reads and writers.
        busy = 48 if LOOPS > 1 else 20
        with concurrent.futures.ThreadPoolExecutor(80) as pool:
            with LoopTraffic(a.p.pid) as trace:
                load = [pool.submit(batch, '/busy', busy) for _ in range(32)]
                queries = [pool.submit(batch, '/query', 12) for _ in range(16)]
                writers = [pool.submit(batch, '/', 120) for _ in range(32)]
                concurrent.futures.wait(load + writers + queries)
                answers = [r for f in load + writers for r in f.result()]
                served = [r for f in queries for r in f.result()]
            check('all writers finish with a stopped log reader', len(answers) == 32 * (busy + 120), len(answers))
            check('database reads finish while loops are busy', len(served) == 192, len(served))
            peak = max((int(n) for n, _ in answers), default=0)
            workers = {thread for _, thread in answers}
            check('busy requests are served on the configured loops', peak == LOOPS and len(workers) >= LOOPS, (peak, workers))
            slow = trace.slow_starts()
            check('each loop answers within 200 ms during busy traffic', not slow, slow)
            with conn() as s, s.makefile('rb') as f:
                expected = [str(n).encode() for n in range(50)]
                s.sendall(b''.join(b'GET /pipeline?' + n + b' HTTP/1.1\r\nhost: x\r\n\r\n' for n in expected))
                replies = [read_response(f)[:2] for _ in expected]
                check('50 pipelined requests all finish in order', replies == [(200, n) for n in expected])
            # Read the first bytes from the slow request before issuing health checks on
            # other connections. The same loop then spends 200 ms continuously on CPU.
            started = threading.Event()
            def spin():
                with conn() as s, s.makefile('rb') as f:
                    s.sendall(b'GET /slow HTTP/1.1\r\nhost: x\r\n\r\n')
                    return read_response(f, started)[:2]
            slow = pool.submit(spin)
            if not started.wait(5): raise TimeoutError('no start marker in slow response')
            t = time.monotonic()
            def health_during_spin():
                with conn() as s:
                    code, _ = request('/healthz', s)
                    return code, round(1000 * (time.monotonic() - t)), not slow.done()
            health = list(pool.map(lambda _: health_during_spin(), range(16 if LOOPS > 1 else 1)))
            if LOOPS == 1:
                check('a 200 ms spin delays another connection on one loop', all(code == 200 and ms >= 100 for code, ms, _ in health), health)
            else:
                check('another loop serves requests during a 200 ms spin', any(code == 200 and ms < 150 and pending for code, ms, pending in health), health)
                check('all health responses succeed with a spinning handler', all(code == 200 for code, _, _ in health), health)
            check('the 200 ms spin finishes its response', slow.result() == (200, b'started\ndone\n'))
        for _ in range(4 if LOOPS > 1 else 1):
            # Leave a full quiet interval. Frequent probes can keep workers active.
            if LOOPS > 1: time.sleep(4)
            with conn() as s:
                _, state = request('/', s)
            if state.split()[0] == b'1': break
        check('extra loops end after load falls', state.split()[0] == b'1', state)
        check('database connections return after loop growth', wait_database_idle() == 0)
        a.back('loop growth', 64, grew=LOOPS > 1)
    finally: a.stop()


def shared_body_limits():
    a = fixture('uploads', static=True)
    sockets = []
    def clients():
        sockets.extend(conn() for _ in range(24))
        if LOOPS == 1: return
        def busy(s):
            for _ in range(12): _, body = request('/busy', s)
            return int(body.split()[0])
        with concurrent.futures.ThreadPoolExecutor(24) as pool:
            peak = max(pool.map(busy, sockets))
        check('body limit requests start with several serving loops', peak == LOOPS, peak)
    try:
        clients()
        for s in sockets:
            s.sendall(b'POST /upload HTTP/1.1\r\nhost: x\r\nexpect: 100-continue\r\ncontent-length: 500000\r\n\r\n')
        results = [response(s)[0] for s in sockets]
        check('four streaming uploads can wait in the whole process', results.count(100) == 4 and results.count(503) == 20, results)
        for s in sockets: s.close()
        sockets.clear()
        clients()
        for s in sockets:
            s.sendall(b'POST /whole HTTP/1.1\r\nhost: x\r\ncontent-length: 500000\r\n\r\n' + b'x' * (384 << 10))
        refused = set()
        until = time.monotonic() + 2
        while time.monotonic() < until and len(refused) < 23:
            readable, _, _ = select.select([s for s in sockets if s not in refused], [], [], max(0, until - time.monotonic()))
            for s in readable:
                if response(s)[0] == 503: refused.add(s)
        waiting = len(sockets) - len(refused)
        check('whole bodies share the process memory limit', 1 <= waiting <= 5, f'{waiting} of 24 bodies still waiting')
        healthy('large bodies are waiting')
        for s in sockets:
            if s not in refused:
                s.sendall(b'x' * (500000 - (384 << 10)))
                check('a held body finishes', response(s)[0] == 200)
        for s in sockets: s.close()
        a.back('shared upload and body limits', 128, grew=LOOPS > 1)
    finally:
        for s in sockets: s.close()
        a.stop()


def wait_database_idle():
    q = "select count(*) from pg_stat_activity where backend_type='client backend' and datname=current_database() and pid<>pg_backend_pid()"
    end = time.monotonic() + 16
    while True:
        count = int(subprocess.check_output([*PSQL, q]))
        if count == 0 or time.monotonic() >= end: return count
        time.sleep(.5)


def process_state():
    issuer = f'http://127.0.0.1:{P+1}'
    class IdentityProvider(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_): pass
        def reply(self, body):
            data = json.dumps(body).encode()
            self.send_response(200)
            self.send_header('content-length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        def do_GET(self):
            self.reply({'issuer': issuer, 'authorization_endpoint': issuer + '/authorize', 'token_endpoint': issuer + '/token'})
        def do_POST(self):
            form = urllib.parse.parse_qs(self.rfile.read(int(self.headers['content-length'])).decode())
            # This provider returns the same answer on purpose. The app must enforce one use.
            claims = {'iss': issuer, 'aud': 'mote-test', 'exp': int(time.time()) + 60,
                      'nonce': form['code'][0], 'sub': 'test-user'}
            payload = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip('=')
            self.reply({'id_token': f'e30.{payload}.c2ln'})
    with http.server.ThreadingHTTPServer(('127.0.0.1', P+1), IdentityProvider) as provider:
        upstream = threading.Thread(target=provider.serve_forever)
        upstream.start()
        try: shared_sign_in_and_rate_limit()
        finally: provider.shutdown(); upstream.join()


def shared_sign_in_and_rate_limit():
    a = fixture()
    try:
        with contextlib.ExitStack() as stack, concurrent.futures.ThreadPoolExecutor(32) as pool:
            groups = {}
            def busy(s):
                answers = pipeline(s, '/busy', 20)
                if any(code != 200 for code, _ in answers): raise RuntimeError(f'busy route returned {answers}')
                return answers[-1][1].split(maxsplit=1)[1], s
            for _ in range(6):
                writers = [stack.enter_context(conn()) for _ in range(32)]
                for worker, s in pool.map(busy, writers): groups.setdefault(worker, []).append(s)
                if len(groups) >= LOOPS and all(len(writers) >= 8 for writers in groups.values()): break
            check('test connections span the configured number of loops', len(groups) >= LOOPS, {w: len(ss) for w, ss in groups.items()})
            clients = [s for group in groups.values() for s in group[:16 if LOOPS > 1 else 32]]
            crossed = LOOPS == 1
            warm = 8 if LOOPS > 1 else 0
            for _ in range(8):
                status, login, headers = request('/auth/login', clients[0], headers=True)
                if status != 302: raise RuntimeError(f'sign-in returned {status}')
                cookie = headers[b'set-cookie'].decode().split(';', 1)[0]
                params = urllib.parse.parse_qs(urllib.parse.urlsplit(headers[b'location'].decode()).query)
                callback = '/auth/callback?' + urllib.parse.urlencode({'state': params['state'][0], 'code': params['nonce'][0]})
                replies = list(pool.map(lambda s: request(callback, s, cookie, warm=warm), clients[1:]))
                successful = [body for code, body in replies if code == 200]
                check('two-step sign-in succeeds exactly once across connections', len(successful) == 1 and sum(code == 403 for code, _ in replies) == len(replies)-1, collections.Counter(code for code, _ in replies))
                if any(body.split(maxsplit=1)[1] != login.split(maxsplit=1)[1] for body in successful): crossed = True
                if crossed: break
            if LOOPS > 1: check('a successful callback ran on a different loop from sign-in', crossed)
            replies = list(pool.map(lambda s: request('/limit', s, warm=warm), clients))
            counts = collections.Counter(code for code, _ in replies)
            used = {body.split(maxsplit=1)[1] for _, body in replies}
            check('the shared rate limit admits exactly eight requests', counts[200] == 8 and counts[429] == len(clients) - 8 and len(used) >= LOOPS, (counts, used))
            readers = [stack.enter_context(s.makefile('rb')) for s in clients]
            for s in clients:
                s.sendall(BUSY * warm + b'GET /drain HTTP/1.1\r\nhost: x\r\n\r\n')
            for f in readers:
                for _ in range(warm): read_response(f)
            at = time.monotonic() + 1
            while time.monotonic() < at:
                with conn() as s: _, waiting = request('/waiting', s)
                if int(waiting) == len(clients): break
                time.sleep(.01)
            check('requests are waiting at SIGTERM', int(waiting) == len(clients), waiting)
            a.p.send_signal(signal.SIGTERM)
            stop = time.monotonic()
            refused = False
            while time.monotonic() - stop < .5:
                with socket.socket() as fresh:
                    fresh.settimeout(.02)
                    try: fresh.connect(('127.0.0.1', P))
                    except ConnectionRefusedError:
                        refused = True
                        break
                    except TimeoutError: pass
                time.sleep(.005)
            check('new connections are refused during the drain', refused and a.p.poll() is None,
                  f'{1000 * (time.monotonic() - stop):.0f} ms, server still draining={a.p.poll() is None}')
            drained = [read_response(f)[:2] for f in readers]
            loop_ids = {body.split(maxsplit=1)[1] for _, body in drained}
            rc = a.p.wait(6)
            check('SIGTERM drains requests on every serving loop', rc == 0 and len(loop_ids) >= LOOPS and all(code == 200 for code, _ in drained), (rc, loop_ids))
    finally:
        if a.p.poll() is None: a.stop()


for part in [few_descriptors, many_clients, slow_uploads, slow_readers, slow_database, workers_and_stuck_logs, shared_body_limits, process_state]:
    if len(sys.argv) < 3 or part.__name__ in sys.argv[2:]: print('==', part.__name__); part()
print('FAILED: ' + ', '.join(failed) if failed else 'all passed'); sys.exit(bool(failed))
