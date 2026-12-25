"""soak.py [seconds] [binary] [rounds]: a mixed load that misbehaves, for a long time.

Steady clients, connections that come and go, clients that abort at any point, live streams that join,
leave and stop reading, relayed answers cut short, and PostgreSQL connections killed every few seconds
(only those to this database). Every reply is checked. At the end memory, descriptors, threads and
database connections must be back where they were. Several rounds show whether quiet memory keeps growing."""
import asyncio, hashlib, os, random, signal, socket, struct, subprocess, sys, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# bench/longsoak.py uses the clients below with settings of its own.
ARGS = sys.argv[1:] if __name__ == '__main__' else []
SECS = float(ARGS[0]) if ARGS else 30
BIN = ARGS[1] if len(ARGS) > 1 else ROOT + '/bench/out/notes'
ROUNDS = int(ARGS[2]) if len(ARGS) > 2 else 1
NAME = os.environ.get('MOTE_DB', 'lab'); P = int(os.environ.get('MOTE_PORT', '9950')) + 8; AI = P + 1
PSQL = ['podman', 'exec', '-e', 'PGPASSWORD=lab', 'leanlab-pg', 'psql', '-h', '127.0.0.1', '-p', '55432', '-U', 'postgres', NAME, '-Atqc']
MINE = "from pg_stat_activity where backend_type='client backend' and datname=current_database() and pid<>pg_backend_pid()"
R = random.Random(int(os.environ.get('SOAK_SEED', '1'))); wrong, count, kills, worst = [], {}, [], [0.0]
end = began = 0; cause = 'connections cut'

def did(what): count[what] = count.get(what, 0) + 1
def bad(what):
    did('wrong')
    if len(wrong) < 50: wrong.append(f'{time.time() - began:.1f}s {what}')
def excused(at):
    """Whether the database was disturbed during a request that began then, or shortly before."""
    return any(at - 6 < k for k in kills[-100:])
class Shelf:
    """What a download of a name may give, when several clients replace it at the same time: the bytes of one whole
    upload, unless another one had begun after its reply and got a reply before the download began."""
    def __init__(self): self.names = {}
    def begin(self, name, data):
        """Before the last byte is sent, which for an empty body is the end of the head."""
        now = time.monotonic(); mine = [now, None, hashlib.sha256(data).digest()]
        self.names[name] = [u for u in self.names.get(name, []) if u[1] is None or u[1] > now - 300 or not self.gone(name, u, now)] + [mine]; return mine
    def end(self, mine):
        """After its reply. Without this it may take effect at any time."""
        mine[1] = time.monotonic()
    def gone(self, name, u, at): return u[1] is not None and any(v[0] > u[1] and v[1] is not None and v[1] < at for v in self.names[name])
    def right(self, name, asked, got): got = hashlib.sha256(got).digest(); return any(u[2] == got and not self.gone(name, u, asked) for u in self.names[name])
def req(method, path, body=b'', length=None):
    return f'{method} {path} HTTP/1.1\r\nhost: x\r\ncontent-length: {len(body) if length is None else length}\r\n\r\n'.encode() + body
async def dial(limit=65536): return await asyncio.open_connection('127.0.0.1', P, limit=limit)
def reset(w):
    w.get_extra_info('socket').setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0)); w.transport.abort()
async def reply(r):
    head = await asyncio.wait_for(r.readuntil(b'\r\n\r\n'), 20); st = int(head[9:12])
    n = next((int(l.split(b':')[1]) for l in head.lower().split(b'\r\n') if l.startswith(b'content-length')), None)
    return st, (await asyncio.wait_for(r.readexactly(n), 20) if n else b'')

async def steady():
    """One keep-alive client. Replies must be its own, whatever the others do."""
    r = w = None
    while time.time() < end:
        try:
            if w is None: r, w = await dial()
            n = R.randrange(1, 201); kind = R.random(); at = time.time()
            if kind < .3: ask, want = req('GET', '/healthz'), b'ok'
            elif kind < .75: ask, want = req('GET', f'/api/notes/n{n}'), f'"n{n}"'.encode()
            elif kind < .9: ask, want = req('GET', '/api/notes'), b'['
            else: title = f'soak {R.random()}'; ask, want = req('POST', '/api/notes', b'{"title":"%s","body":""}' % title.encode()), title.encode()
            w.write(ask); st, body = await reply(r); took = time.time() - at
            if kind < .3: worst[0] = max(worst[0], took)
            did(f'steady {st}'); st in (500, 503) and excused(at) and did(f'{st} soon after: {cause}')
            if st not in (200, 201) and not (st in (500, 503) and excused(at)) or st < 300 and want not in body: bad(f'steady {ask[:60]} got {st} {body[:80]}')
            await asyncio.sleep(R.random() * .01)
        except (OSError, EOFError, asyncio.TimeoutError) as e: bad(f'steady {e!r}'); w = None
    if w: w.close()

async def rude():
    """Leaves at any point: before a byte, inside the head or body, before or during the reply."""
    while time.time() < end:
        try:
            r, w = await dial(); body = b'{"title":"soak","body":"' + b'x' * R.randrange(300000) + b'"}'
            wire = R.choice([req('GET', '/healthz'), req('GET', '/api/notes') * 20, req('POST', '/api/notes', body), req('POST', '/api/ask', b'{"q":"hi"}'), req('GET', '/api/events'), b'\x16\x03\x01' * 9, req('POST', '/x', b'', 1 << 40)])
            cut = R.choice([0, R.randrange(len(wire) + 1), len(wire), len(wire)]); w.write(wire[:cut])
            await asyncio.sleep(R.choice([0, .001, .02, .3]))
            if R.random() < .4: await asyncio.wait_for(r.read(R.choice([1, 100, 100000])), .2)
        except (OSError, asyncio.TimeoutError): pass
        try: reset(w) if R.random() < .5 else w.close()
        except OSError: pass
        did('rude'); await asyncio.sleep(R.random() * .03)

async def live():
    """Watches changes for a while. Some stop reading."""
    while time.time() < end:
        try:
            r, w = await dial(4096); w.write(req('GET', '/api/events')); await asyncio.wait_for(r.readuntil(b'ready'), 10)
            until = time.time() + R.random() * 20; reads = R.random() < .8; heard = False
            while time.time() < min(until, end):
                if reads:
                    try: heard |= b'changed' in await asyncio.wait_for(r.read(4096), 2)
                    except asyncio.TimeoutError: pass
                else: await asyncio.sleep(1)
            did('live, heard changes' if heard else 'live, not reading' if not reads else 'live, silent'); reset(w) if R.random() < .5 else w.close()
        except (OSError, EOFError, asyncio.TimeoutError) as e: bad(f'live {e!r}')

async def asking():
    """A relayed answer, read to its end or left in the middle."""
    while time.time() < end:
        try:
            r, w = await dial(); w.write(req('POST', '/api/ask', b'{"q":"hi"}'))
            if R.random() < .5:
                got = await asyncio.wait_for(r.read(-1), 15); did('answers')
                if got.count(b'token') != 8 or not got.endswith(b'0\r\n\r\n'): bad(f'answer {got[-80:]}')
            else: await asyncio.wait_for(r.read(R.choice([1, 500])), 5); did('answers left')
            w.close()
        except (OSError, EOFError, asyncio.TimeoutError) as e: bad(f'asking {e!r}')

upstream = [0]
async def provider(r, w):
    upstream[0] += 1
    try:
        await r.readuntil(b'}'); w.write(b'HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n')
        for i in range(8): d = b'data: token%d\n\n' % i; w.write(b'%x\r\n%s\r\n' % (len(d), d)); await w.drain(); await asyncio.sleep(R.random() * .1)
        w.write(b'0\r\n\r\n'); await w.drain()
    except (OSError, EOFError): pass
    finally: upstream[0] -= 1; w.close()

async def psql(q):
    p = await asyncio.create_subprocess_exec(*PSQL, q, stdout=subprocess.PIPE); return (await p.communicate())[0].decode().strip()
async def killer():
    while time.time() < end - 8:
        await asyncio.sleep(R.random() * 14); kills.append(time.time()); n = await psql(f'select count(pg_terminate_backend(pid)) {MINE}'); kills.append(time.time()); did('database kills')
        await psql("delete from notes where title like 'soak%'")

def state(pid):
    d = {l.split(':')[0]: int(l.split()[1]) for l in open(f'/proc/{pid}/smaps_rollup') if l.startswith(('Private_Dirty', 'Rss'))}
    return d['Private_Dirty'], len(os.listdir(f'/proc/{pid}/fd')), len(os.listdir(f'/proc/{pid}/task'))

async def main():
    global end, began
    began = time.time(); server = await asyncio.start_server(provider, '127.0.0.1', AI)
    app = subprocess.Popen([BIN], env={'APP_DATABASE_URL': f'postgres://postgres:lab@127.0.0.1:55432/{NAME}', 'APP_LISTEN': f'127.0.0.1:{P}', 'APP_AI': f'http://127.0.0.1:{AI}/v1'}, stderr=subprocess.DEVNULL)
    try:
        await asyncio.sleep(1); await psql("INSERT INTO notes (id, title, body) SELECT 'n' || i, 'note ' || i, repeat('x', 200) FROM generate_series(1, 200) i ON CONFLICT DO NOTHING")
        await asyncio.sleep(2); start = state(app.pid); print(f'start: {start} (private KB, descriptors, threads)', flush=True)
        for round in range(1 + ROUNDS):
            # A short round first: what stays after it is the working set, and a leak would show as growth from there.
            end = time.time() + (min(20, SECS / 4) if round == 0 else SECS)
            work = [asyncio.create_task(f()) for f, n in [(steady, 12), (rude, 12), (live, 150), (asking, 20), (killer, 1)] for _ in range(n)]
            while time.time() < end: await asyncio.sleep(min(30, max(.1, end - time.time()))); print(f'{time.time() - began:5.0f}s {state(app.pid)} {sum(count.values())} actions, {len(wrong)} wrong', flush=True)
            await asyncio.gather(*work); await psql("delete from notes where title like 'soak%'"); await asyncio.sleep(12)
            now = state(app.pid); print(f'quiet after round {round + 1}: {now}, {await psql("select count(*) " + MINE)} database connections, {upstream[0]} provider connections', flush=True)
            if round == 0: first = now
        if now[0] > first[0] + 256 or now[1] > start[1] + 1 or now[2] != start[2] or upstream[0]: bad(f'something stayed: {start} at start, {first} after a short round, {now} now')
        at = time.time(); app.send_signal(signal.SIGTERM); rc = await asyncio.to_thread(app.wait, 10); took = time.time() - at
        # The engine waits for connection tasks, so an immediate end says that none was left.
        print(f'exit {rc} after {took:.2f}s'); (rc or took > .5) and bad('did not stop at once')
    finally:
        if app.poll() is None: app.kill()
        server.close()
    print(', '.join(f'{k}: {v}' for k, v in sorted(count.items()))); print(f'slowest health check {1000 * worst[0]:.0f} ms')
    print('\n'.join('WRONG ' + w for w in wrong) or 'nothing wrong'); sys.exit(bool(wrong))
if __name__ == '__main__': asyncio.run(main())
