"""What notes does at its limits: too few descriptors, too many clients, slow senders, slow readers of
a live stream, a stuck PostgreSQL. After each, health checks must answer and memory, descriptors and
connections must return. Run with ulimit -Sn 8192 or more; the app gets its own limits."""
import atexit, os, resource, signal, socket, subprocess, sys, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = sys.argv[1] if len(sys.argv) > 1 else ROOT + '/bench/out/notes'
NAME = os.environ.get('MOTE_DB', 'lab'); P = int(os.environ.get('MOTE_PORT', '9950')) + 7
DB = f'postgres://postgres:lab@127.0.0.1:55432/{NAME}'
PSQL = ['podman', 'exec', '-e', 'PGPASSWORD=lab', 'leanlab-pg', 'psql', '-h', '127.0.0.1', '-p', '55432', '-U', 'postgres', NAME, '-Atqc']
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
    def __init__(self, soft=1024, hard=524288):
        self.p = subprocess.Popen([BIN], env={'APP_DATABASE_URL': DB, 'APP_LISTEN': f'127.0.0.1:{P}'}, stderr=subprocess.DEVNULL, preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (soft, hard)))
        atexit.register(self.p.kill)
        while ask('/healthz')[0] != 200: time.sleep(.01)
        time.sleep(2.5); self.start = self.state()
    def state(self):
        d = int([l for l in open(f'/proc/{self.p.pid}/smaps_rollup') if l.startswith('Private_Dirty')][0].split()[1])
        return d, len(os.listdir(f'/proc/{self.p.pid}/fd'))
    def back(self, name, slack=128, wait=14):
        """Descriptors return to the start, give or take the pool's; memory to near it."""
        t = time.time()
        while time.time() - t < wait and (self.state()[1] > self.start[1] + 1 or self.state()[0] > self.start[0] + slack): time.sleep(.5)
        now = self.state(); check(f'{name}: memory and descriptors return', now[0] <= self.start[0] + slack and now[1] <= self.start[1] + 1, f'{self.start} at start, {now} after {time.time() - t:.0f}s (KB, descriptors)')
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

for part in [few_descriptors, many_clients, slow_uploads, slow_readers, slow_database]:
    if len(sys.argv) < 3 or part.__name__ in sys.argv[2:]: print('==', part.__name__); part()
print('FAILED: ' + ', '.join(failed) if failed else 'all passed'); sys.exit(bool(failed))
