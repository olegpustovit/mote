"""A soak for a day, without anybody watching.

  longsoak.py start [hours, 24 unless given]   as the systemd user unit mote-soak, at low priority
  longsoak.py status                           the last minutes, and the verdict once there is one
  longsoak.py stop                             ends it now, with a verdict on what there is

It has a PostgreSQL container of its own (mote-soak-pg), copies of the binaries, and a directory under
~/.cache/mote-soak. One notes app lives as long as the soak, under the load of soak.py; its memory is compared in
quiet windows, 24 of them. A second one is restarted under load. PostgreSQL loses its connections every minute or so, and is
restarted or killed about every half hour. The files example, once it exists, takes uploads and gives them back.
minutes.csv has a line for every minute: memory, descriptors, errors, latency. Afterwards everything is removed but
the directory. Fails if a reply was wrong, a task panicked, memory or descriptors grew, or an app died.
Requests that got no answer or a 500 while the whole machine stood still are counted apart, and the verdict says so."""
import asyncio, csv, glob, hashlib, json, os, random, re, shutil, signal, socket, statistics, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__)); UNIT = PG = 'mote-soak'; PG += '-pg'
BASE = int(os.environ.get('MOTE_SOAK_PORT', '19970')); STORE = os.path.expanduser('~/.cache/mote-soak')
A, B, FILES, DB = BASE + 8, BASE + 10, BASE + 11, BASE + 12
URL = f'postgres://postgres:soak@127.0.0.1:{DB}/soak'

def taken():
    def used(p):
        with socket.socket() as s: s.settimeout(1); return s.connect_ex(('127.0.0.1', p)) == 0
    return [p for p in (A, A + 1, B, FILES, DB) if used(p)]
def latest(): return max(glob.glob(STORE + '/*/'), default=None)
def start(hours):
    root = os.path.dirname(HERE)
    if subprocess.run(['systemctl', '--user', 'is-active', '-q', UNIT]).returncode == 0: sys.exit('it is running already')
    if taken(): sys.exit(f'ports in use: {taken()}; MOTE_SOAK_PORT chooses others')
    commit = subprocess.run(['git', '-C', root, 'describe', '--always', '--dirty'], capture_output=True, text=True).stdout.strip()
    d = f'{STORE}/{time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())}-{commit}'; os.makedirs(d + '/files')
    notes = root + '/bench/out/notes'
    if not os.path.exists(notes): sys.exit('run bench/build-static.sh first')
    shutil.copy2(notes, d + '/notes')
    if os.path.isdir(root + '/crates/mote-files'):
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-files', '--example', 'files'], cwd=root, check=True); shutil.copy2(root + '/target/release/examples/files', d + '/files-app')
    for f in ('soak.py', 'longsoak.py'): shutil.copy2(f'{HERE}/{f}', d)
    subprocess.run(['systemctl', '--user', 'reset-failed', UNIT], stderr=subprocess.DEVNULL)
    limits = {'Nice': 19, 'CPUWeight': 5, 'IOWeight': 5, 'IOSchedulingClass': 'idle', 'MemoryMax': '3G', 'LimitNOFILE': 16384, 'KillMode': 'mixed', 'TimeoutStopSec': 120,
              # Should the script hang, the unit still ends.
              'RuntimeMaxSec': int(hours * 3600 + 1800), 'ExecStopPost': f'{shutil.which("podman")} rm -f -i -v {PG}', 'StandardOutput': f'append:{d}/log.txt', 'StandardError': f'append:{d}/log.txt'}
    subprocess.run(['systemd-run', '--user', '--unit', UNIT, '--working-directory', d, *[f'--property={k}={v}' for k, v in limits.items()], f'--setenv=MOTE_SOAK_PORT={BASE}', sys.executable, '-u', d + '/longsoak.py', 'run', str(hours)], check=True)
    print('results in', d)
def status():
    d = latest() or sys.exit('there is none')
    print(d); subprocess.run(['systemctl', '--user', 'show', '-P', 'ActiveState', UNIT]); subprocess.run(['tail', '-n', '12', d + 'minutes.csv'])
    print(open(d + 'verdict.txt').read() if os.path.exists(d + 'verdict.txt') else 'no verdict yet')

if __name__ == '__main__' and sys.argv[1:2] != ['run'] and sys.argv[1:2] != ['probe']:
    {'start': lambda: start(float(sys.argv[2]) if len(sys.argv) > 2 else 24), 'status': status, 'stop': lambda: subprocess.run(['systemctl', '--user', 'stop', UNIT])}.get((sys.argv[1:] or ['help'])[0], lambda: print(__doc__))(); sys.exit()

def probe():
    """A process of its own, so that latency is the app's and not that of the clients here. One line per second."""
    while True:
        line = [time.time()]
        for path in (b'/healthz', b'/api/notes/n5'):
            t = time.perf_counter(); ok = False
            try:
                with socket.create_connection(('127.0.0.1', A), 15) as s:
                    s.sendall(b'GET ' + path + b' HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n'); got = b''
                    while d := s.recv(65536): got += d
                ok = got.startswith(b'HTTP/1.1 200')
            except OSError: pass
            line += [ok, 1000 * (time.perf_counter() - t)]
        print(json.dumps(line), flush=True); time.sleep(max(0, 1 - (time.time() - line[0])))

import soak
R = random.Random(); restarts = []; quiet = []; probes = []; notes = []; apps = {}; stop = asyncio.Event(); shelf = soak.Shelf()
did = soak.did; seen = {}
def say(what): print(time.strftime('%F %T'), what, flush=True); notes.append(what)
stalls = []; doubts = []; lost = {}
LOST = re.compile(r"TimeoutError|IncompleteReadError|ConnectionResetError|BrokenPipeError|got 50[03]|answer b''$|probes failed|ended with 0 after")
def bad(what):
    """No answer may be the machine's doing; whether it stood still is known only a little later. Anything else is wrong at once."""
    if LOST.search(what): doubts.append((time.time(), what))
    else: wrong(what)
def stood(since): stalls.append((since, time.time()))
def settle(age=45):
    """A request lost from 5 s before a stall to 30 s after it is the machine's; one at any other time is the app's."""
    now = time.time(); old = [d for d in doubts if d[0] < now - age]; doubts[:] = [d for d in doubts if d[0] >= now - age]
    for at, what in old:
        if any(a - 5 <= at <= b + 30 for a, b in stalls): did('lost in a stall'); kind = re.sub(r'[0-9.]+', '#', what)[:90]; lost[kind] = lost.get(kind, 0) + 1
        else: wrong(what, at)
def wrong(what, at=None):
    """Each kind of fault once, with the time of the first and their number."""
    did('wrong'); kind = re.sub(r'[0-9.]+', '#', what)[:90]; seen[kind] = seen.get(kind, 0) + 1
    if seen[kind] == 1 and len(soak.wrong) < 100: soak.wrong.append((time.strftime('%F %T', time.localtime(at)), kind, what)); say('WRONG ' + what)
soak.bad = bad

def launch(name, *args, **env):
    """What an app logs goes through grep, which keeps errors, up to 20 MB of them."""
    p = subprocess.Popen([os.path.abspath(args[0]), *args[1:]], env=env, stderr=subprocess.PIPE)
    subprocess.Popen(f"grep --line-buffered -v '\"level\":\"info\"' | stdbuf -o0 head -c 20000000 >> {name}.log", shell=True, stdin=p.stderr, start_new_session=True); p.stderr.close()
    apps[name] = p; return p
def notes_app(name, port): return launch(name, './notes', APP_DATABASE_URL=URL, APP_LISTEN=f'127.0.0.1:{port}', APP_AI=f'http://127.0.0.1:{soak.AI}/v1')
async def run(*cmd):
    p = await asyncio.create_subprocess_exec(*cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT); out = (await p.communicate())[0].decode().strip(); return p.returncode, out
async def answers(port, tries=300):
    for _ in range(tries):
        try: r, w = await asyncio.open_connection('127.0.0.1', port); w.write(soak.req('GET', '/healthz')); st, _ = await soak.reply(r); w.close(); return st == 200
        except (OSError, EOFError, asyncio.TimeoutError): await asyncio.sleep(.1)
    return False
async def database():
    """Waits until PostgreSQL answers. Requests meanwhile may fail."""
    for _ in range(1200):
        soak.kills.append(time.time())
        if (await run(*soak.PSQL, 'select 1'))[1] == '1': soak.kills.append(time.time()); return
        await asyncio.sleep(.1)
    say('PostgreSQL did not come back'); bad('PostgreSQL did not come back'); stop.set()

async def disturb(until):
    """Now a restart or a crash of PostgreSQL, otherwise only its connections."""
    while time.time() < until - 20:
        await asyncio.sleep(min(R.random() * 80, max(0, until - 20 - time.time())))
        soak.kills.append(time.time()); del soak.kills[:-200]
        if R.random() < DISTURB: how = R.choice([('restart', '-t', '5'), ('kill',)]); soak.cause = 'PostgreSQL ' + how[0]; say(soak.cause); await run('podman', *how, PG); how[0] == 'kill' and await run('podman', 'start', PG); did('database ' + how[0])
        else: soak.cause = 'connections cut'; notes.append(soak.cause); await soak.psql(f'select count(pg_terminate_backend(pid)) {soak.MINE}'); did('database kills')
        await database(); await soak.psql("delete from notes where title like 'soak%'")

async def restart():
    """The second app, under a few clients, stopped and started. A stop finishes what has begun."""
    while not stop.is_set():
        try: await asyncio.wait_for(stop.wait(), (.5 + R.random()) * RESTART); return
        except asyncio.TimeoutError: pass
        p = apps['restarted']; restarts.append(time.time()); at = time.time(); p.send_signal(signal.SIGTERM)
        try: rc = await asyncio.to_thread(p.wait, 30)
        except subprocess.TimeoutExpired: rc = 'none'; p.kill()
        if rc != 0 or time.time() - at > 8: bad(f'the restarted app ended with {rc} after {time.time() - at:.1f}s')
        notes_app('restarted', B); ok = await answers(B); restarts.append(time.time()); did('app restarts')
        if not ok: bad('the restarted app did not come up'); stop.set()
async def visitor():
    r = w = None
    while not stop.is_set():
        at = time.time()
        try:
            if w is None: r, w = await asyncio.open_connection('127.0.0.1', B)
            n = R.randrange(1, 201); w.write(soak.req('GET', f'/api/notes/n{n}')); st, body = await soak.reply(r); did(f'restarted {st}'); st in (500, 503) and soak.excused(at) and did(f'{st} soon after: {soak.cause}')
            if st == 200 and f'"n{n}"'.encode() not in body or st != 200 and not soak.excused(at): bad(f'restarted app: n{n} got {st} {body[:80]}')
        except (OSError, EOFError, asyncio.TimeoutError) as e:
            if not any(at - 1 < x for x in restarts[-2:]) and len(restarts) % 2 == 0 and not soak.excused(at): bad(f'restarted app: {e!r}')
            w = None; await asyncio.sleep(.1)
        await asyncio.sleep(R.random() * .1)

async def filing():
    """Uploads that finish, stop, or come slowly. What was stored comes back unchanged. Few are large: this goes to the
    disk, and a day of it should stay near 100 GB."""
    while time.time() < soak.end:
        name = f'f{R.randrange(40)}'; data = R.randbytes(R.choice([0, 1000, 70000] * 3 + [R.randrange(8 << 20)])); at = time.time()
        try:
            r, w = await asyncio.open_connection('127.0.0.1', FILES); cut = R.random() < .3
            part = data[:R.randrange(len(data) + 1)] if cut else data
            if len(part) == len(data): mine = shelf.begin(name, data)
            w.write(soak.req('PUT', '/files/' + name, b'', len(data)))
            for i in range(0, len(part), 65536): w.write(part[i:i + 65536]); await w.drain(); R.random() < .02 and await asyncio.sleep(R.random())
            if len(part) < len(data): did('uploads cut'); w.close(); continue
            st, body = await soak.reply(r); did(f'uploads {st}')
            if st != 200 or hashlib.sha256(data).hexdigest().encode() not in body: bad(f'upload of {len(data)} got {st} {body[:100]}'); w.close(); continue
            shelf.end(mine); asked = time.monotonic(); w.write(soak.req('GET', '/files/' + name)); head = await asyncio.wait_for(r.readuntil(b'\r\n\r\n'), 20)
            n = next(int(l.split(b':')[1]) for l in head.lower().split(b'\r\n') if l.startswith(b'content-length'))
            if R.random() < .2: did('downloads left')
            else:
                got = await asyncio.wait_for(r.readexactly(n), 60); did('downloads')
                if head[9:12] != b'200' or not shelf.right(name, asked, got): bad(f'download of {name}: {head[9:12]} and {len(got)} bytes that nobody stored, or that had been replaced')
            w.close()
        except (OSError, EOFError, asyncio.TimeoutError) as e: bad(f'files after {time.time() - at:.0f}s: {e!r}')
        await asyncio.sleep(R.random() * 2)

async def lag():
    """When this process does not get to run, or the machine slept, a client's time limits mean nothing."""
    while not stop.is_set():
        at = time.time(); await asyncio.sleep(.5)
        if time.time() - at > 2.5: soak.kills.append(time.time()); soak.cause = 'a pause of the machine'; did('pauses of the machine'); stood(at); say(f'nothing ran for {time.time() - at:.1f}s')

def sync():
    with open('witness', 'w') as f: f.write('x' * 5000); f.flush(); os.fsync(f.fileno())
async def disk():
    """When the disk stands still for everybody, so does PostgreSQL, and requests time out rightly."""
    while not stop.is_set():
        at = time.time(); wait = asyncio.create_task(asyncio.to_thread(sync))
        while not (await asyncio.wait([wait], timeout=1))[0]: soak.kills.append(time.time())
        if time.time() - at > 2: soak.kills.append(time.time()); soak.cause = 'a stall of the disk'; did('stalls of the disk'); stood(at); say(f'the disk stood still for {time.time() - at:.1f}s')
        await asyncio.sleep(1)

def mid(v, q): v = sorted(v); return round(v[min(len(v) - 1, int(q * len(v)))], 1) if v else ''
async def minutes(measured):
    """One line for every minute. Ends the soak if an app died or the disk fills up."""
    with open('minutes.csv', 'w', newline='') as f:
        out = csv.writer(f); out.writerow('time,load,actions,wrong,errors_5xx,health_p50_ms,health_p99_ms,health_max_ms,read_p50_ms,read_p99_ms,probe_failures,db_connections,app_private_kb,app_fds,app_threads,restarted_private_kb,restarted_fds,files_private_kb,files_fds,events'.split(','))
        while not stop.is_set():
            try: await asyncio.wait_for(stop.wait(), 60)
            except asyncio.TimeoutError: pass
            got, probes[:] = list(probes), []; events, notes[:] = '; '.join(notes), []
            settle()
            row = [time.strftime('%F %T'), round(os.getloadavg()[0], 1), sum(soak.count.values()), soak.count.get('wrong', 0), sum(v for k, v in soak.count.items() if k.endswith(('500', '503')))]
            health, read = [x[2] for x in got if x[1]], [x[4] for x in got if x[3]]; measured.append(mid(health, .99) if health else 9999.)
            failed = sum(not x[1] or not x[3] and not soak.excused(x[0]) for x in got); failed and bad(f'{failed} probes failed in the last minute')
            row += [mid(health, .5), mid(health, .99), mid(health, 1), mid(read, .5), mid(read, .99), failed, (await run(*soak.PSQL, 'select count(*) ' + soak.MINE))[1][:20]]
            for name in ('app', 'restarted', 'files'):
                try: row += soak.state(apps[name].pid)[:3 if name == 'app' else 2]
                except (KeyError, OSError): row += ['', ''] + [''] * (name == 'app')
                if name in apps and name != 'restarted' and apps[name].poll() is not None: bad(f'{name} died: {apps[name].returncode}'); stop.set()
            out.writerow([*row, events]); f.flush()
            if shutil.disk_usage('.').free < 2 << 30: bad('the disk is nearly full'); stop.set()

async def load(until):
    soak.end = until
    crowd = [(soak.steady, 6), (soak.rude, 6), (soak.live, 60), (soak.asking, 8)] + [(filing, 6)] * ('files' in apps)
    await asyncio.gather(disturb(until), *[f() for f, n in crowd for _ in range(n)])

async def main(hours):
    global DISTURB, RESTART
    secs = hours * 3600; cycle = max(60, secs / 24); DISTURB = max(1 / 40, min(.3, 240 / secs)); RESTART = max(45, min(1200, secs / 20))
    loop = asyncio.get_running_loop()
    for s in (signal.SIGTERM, signal.SIGINT): loop.add_signal_handler(s, lambda: (say('asked to stop'), stop.set()))
    soak.began = began = time.time(); soak.P, soak.AI, soak.R = A, A + 1, R
    soak.PSQL = ['podman', 'exec', '-e', 'PGPASSWORD=soak', PG, 'psql', '-h', '127.0.0.1', '-p', str(DB), '-U', 'postgres', 'soak', '-Atqc']
    await run('podman', 'rm', '-f', '-i', '-v', PG)
    rc, out = await run('podman', 'run', '-d', '--log-driver', 'none', '--name', PG, '--network', 'host', '--cpu-shares', '50', '--memory', '1g', '-e', 'POSTGRES_PASSWORD=soak', '-e', 'POSTGRES_DB=soak', 'docker.io/library/postgres:18-alpine', '-c', f'port={DB}', '-c', 'listen_addresses=127.0.0.1',
        # Only a crash of the machine would need it, and a day of commits would wear the disk.
        '-c', 'fsync=off')
    if rc: sys.exit(out)
    await asyncio.sleep(3); await database()
    provider = await asyncio.start_server(soak.provider, '127.0.0.1', soak.AI)
    notes_app('app', A); await answers(A); notes_app('restarted', B)
    if os.path.exists('files-app'): launch('files', './files-app', f'127.0.0.1:{FILES}', 'files'); await answers(FILES)
    await soak.psql("INSERT INTO notes (id, title, body) SELECT 'n' || i, 'note ' || i, repeat('x', 200) FROM generate_series(1, 200) i ON CONFLICT DO NOTHING")
    say(f'{hours} hours; a quiet window every {cycle:.0f}s; apps ' + ', '.join(f'{k} {v.pid}' for k, v in apps.items()))
    seer = await asyncio.create_subprocess_exec(sys.executable, '-u', __file__, 'probe', stdout=subprocess.PIPE)
    async def hear():
        async for l in seer.stdout: probes.append(json.loads(l))
    measured = []; side = [asyncio.create_task(f) for f in (restart(), minutes(measured), lag(), hear(), disk(), *[visitor() for _ in range(4)])]
    while not stop.is_set() and time.time() < began + secs - 30:
        work = asyncio.create_task(load(min(time.time() + cycle - 25, began + secs - 25))); halt = asyncio.create_task(stop.wait())
        await asyncio.wait([work, halt], return_when=asyncio.FIRST_COMPLETED); halt.cancel()
        if stop.is_set(): soak.end = 0; work.cancel(); await asyncio.gather(work, return_exceptions=True); break
        if work.exception(): bad(f'the soak itself failed: {work.exception()!r}'); break
        # The pool closes its connections after 10 s, and the engine gives memory back in a quiet second. The probe
        # is a small, steady guest, but it would keep the database connection.
        seer.send_signal(signal.SIGSTOP); await asyncio.sleep(16)
        quiet.append([soak.state(apps[n].pid) for n in ('app', 'files') if n in apps]); say(f'quiet: {quiet[-1]}'); seer.send_signal(signal.SIGCONT)
    stop.set(); seer.kill(); side[3].cancel(); await asyncio.gather(*side, return_exceptions=True); provider.close()
    for name, p in apps.items():
        if p.poll() is None:
            p.send_signal(signal.SIGTERM)
            try: rc = await asyncio.to_thread(p.wait, 15)
            except subprocess.TimeoutExpired: rc = 'none, killed'; p.kill()
            if rc != 0: bad(f'{name} ended with {rc} when it was stopped')
    await run('podman', 'rm', '-f', '-i', '-v', PG); shutil.rmtree('files', ignore_errors=True); verdict(time.time() - began, secs, measured); return bool(soak.wrong)

def verdict(took, secs, measured):
    """Memory: the median of the last third of the quiet windows against that of the first third, which knows the load."""
    settle(-1)
    lines = [f'{took / 3600:.2f} of {secs / 3600:g} hours, {sum(soak.count.values())} actions, {len(measured)} minutes']
    for i, name in enumerate(n for n in ('app', 'files') if n in apps):
        got = [q[i] for q in quiet]; third = max(1, len(got) // 3)
        if len(got) < 3: lines.append(f'{name}: too few quiet windows to say anything about memory'); continue
        (m0, f0), (m1, f1) = [[statistics.median(x[k] for x in part) for k in (0, 1)] for part in (got[:third], got[-third:])]
        lines.append(f'{name}: quiet memory {m0:.0f} KB at first, {m1:.0f} KB at last, at most {max(x[0] for x in got)}; descriptors {f0:g} and {f1:g}; threads {got[-1][2]}')
        if m1 > m0 + 256: bad(f'{name}: quiet memory grew by {m1 - m0:.0f} KB')
        if f1 > f0 + 1: bad(f'{name}: descriptors grew by {f1 - f0:g}')
    if measured: lines.append(f'health checks, 99th percentile of a minute: {mid(measured, .5)} ms in the middle, {mid(measured, 1)} ms in the worst minute (low priority: it depends on what else the machine did)')
    said = {}
    for name in apps:
        for l in open(name + '.log', errors='replace') if os.path.exists(name + '.log') else ():
            try: what = json.loads(l)['msg']
            except (ValueError, KeyError): what = l.strip()[:60]
            said[f'{name}: {what}'] = said.get(f'{name}: {what}', 0) + 1
    if any('panick' in k for k in said): bad('a task panicked')
    lines += ['errors logged: ' + (', '.join(f'{k} ({v})' for k, v in sorted(said.items(), key=lambda x: -x[1])[:20]) or 'none'), ', '.join(f'{k}: {v}' for k, v in sorted(soak.count.items()))]
    lines += [f'LOST while the machine stood still: {kind} ({n})' for kind, n in lost.items()]
    lines += [f'WRONG {at} {what}' + f' ({seen[kind]} like it)' * (seen[kind] > 1) for at, kind, what in soak.wrong]; early = took < secs - 60
    lines.append(('FAILED' if soak.wrong else 'PASSED') + (f', apart from {sum(lost.values())} requests lost in {len(stalls)} stalls of the machine' if lost else '') + (', but it ended early' if early else ''))
    open('verdict.txt', 'w').write('\n'.join(lines) + '\n'); print('\n'.join(lines), flush=True)

if __name__ == '__main__':
    if sys.argv[1] == 'probe': probe()
    sys.exit(asyncio.run(main(float(sys.argv[2]))))
