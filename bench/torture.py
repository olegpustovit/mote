import atexit, socket, subprocess, time, os, threading, signal, sys
ROOT=os.path.dirname(os.path.dirname(os.path.abspath(__file__))); BIN=sys.argv[1] if len(sys.argv)>1 else ROOT+'/bench/out/notes'; NAME=os.environ.get('MOTE_DB','lab'); DB='postgres://postgres:lab@127.0.0.1:55432/'+NAME
LOOPS=int(os.environ.get("MOTE_LOOPS", "1"))
# A supplied binary is used as-is. Build it with notes' loops feature for a multicore run.
if LOOPS > 1 and len(sys.argv) == 1:
    subprocess.run(['cargo', 'build', '--release', '-p', 'notes', '--features', 'loops'], cwd=ROOT, check=True)
    BIN = os.path.join(ROOT, os.environ.get('CARGO_TARGET_DIR', 'target'), 'release', 'notes')
APP_ENV={"APP_LOOPS": str(LOOPS)}
def psql(q): return subprocess.run(['podman','exec','-e','PGPASSWORD=lab','leanlab-pg','psql','-h','127.0.0.1','-p','55432','-U','postgres',NAME,'-Atqc',q],capture_output=True,text=True,check=True).stdout.strip()
def conn(p): s=socket.create_connection(('127.0.0.1',p)); s.settimeout(8); return s
def rd(s):
    b=b''
    while b'\r\n\r\n' not in b:
        d=s.recv(65536)
        if not d: return b,b''
        b+=d
    h,r=b.split(b'\r\n\r\n',1); n=int([x for x in h.lower().split(b'\r\n') if x.startswith(b'content-length')][0].split(b':')[1])
    while len(r)<n:
        d=s.recv(65536)
        if not d: raise EOFError('incomplete response body')
        r+=d
    return h,r
def one(p,raw):
    s=conn(p); s.sendall(raw)
    try: h,r=rd(s); return int(h[9:12]) if h else 0
    except Exception as e: return repr(e)
    finally: s.close()
G=lambda path:f'GET {path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode()
failures=[]
def check(n,ok,info=''):
    print(('PASS ' if ok else 'FAIL ')+n,info)
    if not ok: failures.append(n)

import http.server, socketserver, json
cancelled=threading.Event()
class Up(http.server.BaseHTTPRequestHandler):
    protocol_version='HTTP/1.1'
    def log_message(self,*a): pass
    def do_POST(self):
        n=int(self.headers['content-length']); self.rfile.read(n)
        self.send_response(200); self.send_header('transfer-encoding','chunked'); self.end_headers()
        if self.path == '/cancel':
            self.wfile.write(b'5\r\nstart\r\n'); self.wfile.flush()
            self.connection.settimeout(3)
            try:
                if not self.connection.recv(1): cancelled.set()
            except ConnectionResetError: cancelled.set()
            except TimeoutError: pass
            self.close_connection=True
            return
        for i in range(8):
            d=b'data: token%d\\n\\n'%i; self.wfile.write(b'%x\r\n'%len(d)+d+b'\r\n'); self.wfile.flush(); time.sleep(.25)
        self.wfile.write(b'0\r\n\r\n')
class S(socketserver.ThreadingMixIn,http.server.HTTPServer): daemon_threads=True; request_queue_size=1024
# The port before the app's, so that several of these can run at a time.
P=int(os.environ.get('MOTE_PORT','9900')); AI=P-1
threading.Thread(target=S(('127.0.0.1',AI),Up).serve_forever,daemon=True).start()
def dirty(): return int([l for l in open(f'/proc/{a.pid}/smaps_rollup') if l.startswith('Private_Dirty')][0].split()[1])
def threads(): return len(os.listdir(f'/proc/{a.pid}/task'))
a=subprocess.Popen([BIN],env={**APP_ENV,'APP_DATABASE_URL':DB,'APP_LISTEN':f'127.0.0.1:{P}','APP_AI':f'http://127.0.0.1:{AI}/v1'},stderr=subprocess.DEVNULL)
def stop_app():
    if a.poll() is None: a.kill(); a.wait()
atexit.register(stop_app)
time.sleep(.5)
idle=dirty()

# The cases below read single notes, so a new database needs some first.
psql("INSERT INTO notes (id, title, body) SELECT 'n' || i, 'note ' || i, repeat('x', 200) FROM generate_series(1, 200) i ON CONFLICT DO NOTHING")
s=conn(P)
for c in G('/api/notes/n5'): s.sendall(bytes([c])); time.sleep(.001)
check('byte-at-a-time request', b'"n5"' in rd(s)[1])
s.sendall(G('/healthz')*50); ok=0
buf=b''
while buf.count(b'HTTP/1.1 200')<50: buf+=s.recv(65536)
check('50 pipelined requests', buf.count(b'HTTP/1.1 200')==50)
check('garbage -> 400', one(P,b'\x16\x03\x01\x02\x00\r\n\r\n')==400)
check('chunked refused', one(P,b'POST /api/notes HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n')==411)
check('duplicate content-length refused', one(P,b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: 1\r\ncontent-length: 2\r\n\r\nab')==400)
check('oversized body refused', one(P,b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: 99999999\r\n\r\n')==413)
check('bare LF rejected', one(P,b'GET / HTTP/1.1\nHost: x\n\n')==400)
check('oversized header refused', one(P,b'GET / HTTP/1.1\r\nhost: x\r\nx: '+b'a'*20000+b'\r\n\r\n')==431)

# Keep writing after the rejection. FIN must arrive before the engine closes the read side.
def rejected_upload(raw, status):
    with conn(P) as s:
        s.sendall(raw + b'x'*8192)
        h, body = rd(s)
        ok = h.startswith(f'HTTP/1.1 {status} '.encode()) and not body and s.recv(1) == b''
        s.sendall(b'x'*8192)
        s.shutdown(socket.SHUT_WR)
        return ok

for status, raw in [
    (400, b'POST / HTTP/1.1\r\nhost: x\r\ncontent-length: 1\r\ncontent-length: 2\r\n\r\n'),
    (411, b'POST / HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n'),
    (413, b'POST / HTTP/1.1\r\nhost: x\r\ncontent-length: 1048577\r\n\r\n'),
    (431, b'POST / HTTP/1.1\r\nhost: x\r\nx: ' + b'x'*20000 + b'\r\n\r\n'),
]:
    try: check(f'{status} reaches a client still uploading', rejected_upload(raw, status))
    except OSError as e: check(f'{status} reaches a client still uploading', False, repr(e))

slow=[conn(P) for _ in range(300)]
for x in slow: x.sendall(b'GET /healthz HTT')
t=time.time(); r=one(P,G('/api/notes')); check('300 half-sent requests do not block others', r==200, f'{(time.time()-t)*1000:.1f}ms')
for x in slow: x.sendall(b'P/1.1\r\nhost: x\r\n\r\n')
check('...and they all finish', all(rd(x)[1]==b'ok' for x in slow)); [x.close() for x in slow]
s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,2048); s.connect(('127.0.0.1',P)); s.settimeout(20)
s.sendall(G('/assets/app-1a2b3c4d.js')*40); time.sleep(.5); check('stalled reader does not block others', one(P,G('/healthz'))==200)
got=b''
want=40*os.path.getsize(ROOT+'/apps/notes/dist/assets/app-1a2b3c4d.js.br')
while got.count(b'HTTP/1.1 200')<40 or len(got)<want:
    d=s.recv(65536)
    if not d: break
    got+=d
check('stalled reader gets every byte', len(got)>=want, f'{len(got)} bytes')
one(P,G('/api/notes')); psql("select pg_terminate_backend(pid) from pg_stat_activity where backend_type='client backend' and datname=current_database() and pid<>pg_backend_pid()"); time.sleep(.2)
check('recovers after Postgres kills its connections', one(P,G('/api/notes'))==200)
psql("begin; alter table notes rename to notes_x; commit"); r1=one(P,G('/api/notes')); psql("alter table notes_x rename to notes"); r2=one(P,G('/api/notes')); check('SQL error is a 500, next request works', (r1,r2)==(500,200), (r1,r2))
# fairness: hold a lock so every DB request waits
lk=subprocess.Popen(['podman','exec','-e','PGPASSWORD=lab','leanlab-pg','psql','-h','127.0.0.1','-p','55432','-U','postgres',NAME,'-qc','begin; lock notes; select pg_sleep(3); commit'],stdout=subprocess.DEVNULL); time.sleep(.6)
q=[conn(P) for _ in range(20)]; [x.sendall(G('/api/notes')) for x in q]; time.sleep(.2)
t=time.time(); r=one(P,G('/healthz')); d=(time.time()-t)*1000; check('healthz stays fast while 20 queries are stuck', r==200 and d<50, f'{r} {d:.0f}ms'); lk.wait(); [x.close() for x in q]

base=dirty()
def drainall(s):
    b=b''
    while True:
        try: d=s.recv(65536)
        except Exception as e: return b+repr(e).encode()
        if not d: return b
        b+=d
body=b'{"q":"hi"}'
ask=b'POST /api/ask HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n'%len(body)+body
t0=time.time(); cs=[conn(P) for _ in range(200)]; [x.sendall(ask) for x in cs]; time.sleep(1); m=dirty(); th=threads(); r0=time.time(); hz=one(P,G('/healthz')); hz_ms=(time.time()-r0)*1000
outs=[drainall(x) for x in cs]; el=time.time()-t0
check('200 AI-style streams at once', all(o.count(b'token')==8 and o.endswith(b'0\r\n\r\n') for o in outs), f'{el:.1f}s total (one takes 2.0s), {(m-base)/200:.1f} KB each, {th} thread, healthz {hz_ms:.1f}ms')
s=conn(P); s.sendall(ask); g=[]; t0=time.time()
while True:
    d=s.recv(65536)
    if not d: break
    g.append(time.time()-t0)
check('tokens arrive as they are made, not at the end', len(g)>=8 and g[0]<.2 and g[-1]>1.5)
# The AI burst and PostgreSQL pool can both return memory during the sample.
# Give them their idle period before counting the live-update connections.
for s in cs: s.close()
t0=time.monotonic(); base=dirty()
while base > idle+32 and time.monotonic()-t0 < 12: time.sleep(.25); base=dirty()
es=[conn(P) for _ in range(1000)]; [x.sendall(G('/api/events')) for x in es]
for x in es:
    b=b''
    while b'ready' not in b and (d:=x.recv(4096)): b+=d
time.sleep(2.5); m=dirty(); t0=time.time(); nb=b'{"title":"live","body":""}'; r=one(P,b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n'%len(nb)+nb)
def receive(s, marker):
    seen=b''
    while marker not in seen and (data:=s.recv(4096)): seen+=data
    return marker in seen
ok=all([receive(x, b'changed') for x in es]); check('1000 live-update clients all hear a change', r==201 and ok, f'{(time.time()-t0)*1000:.0f}ms, {(m-base)/1000:.2f} KB each ({base} KB before, {m} KB held)')
# Buffers go back when the app falls idle and its database connections close, 10 s after the last work.
[x.close() for x in es]; t0=time.time(); kept=dirty()
while kept > idle+96 and time.time()-t0 < 15: time.sleep(.5); kept=dirty()
check('private memory recovers after 1000 live clients leave', kept <= idle+96, f'{idle} KB fresh, {m} KB held, {kept} KB after {time.time()-t0:.1f}s')
# Run the large-body case after measuring live clients. PostgreSQL retains its large I/O
# buffers for the pool idle period, which would otherwise dominate the connection sample.
one(P,G('/api/notes/n5'))
own=[l for l in subprocess.run(['ss','-Htnop','dst','127.0.0.1:55432'],capture_output=True,text=True).stdout.splitlines() if f'pid={a.pid},' in l]
check('connections to the database are kept alive, so that a vanished server is noticed', own and all('timer:(keepalive' in l for l in own), own)
b=b'{"title":"big","body":"'+b'x'*600000+b'"}'; r=one(P,b'POST /api/notes HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n'%len(b)+b); check('600 KB body accepted', r==201, r)
psql("delete from notes where title in ('live','big')")
lk=subprocess.Popen(['podman','exec','-e','PGPASSWORD=lab','leanlab-pg','psql','-h','127.0.0.1','-p','55432','-U','postgres',NAME,'-qc','begin; lock notes; select pg_sleep(2); commit'],stdout=subprocess.DEVNULL); time.sleep(.6)
waiting=max(20, LOOPS*20)
q=[conn(P) for _ in range(waiting)]; [x.sendall(G('/api/notes')) for x in q]; ev=conn(P); ev.sendall(G('/api/events')); time.sleep(.3); a.send_signal(signal.SIGTERM); t0=time.time()
st=[]
for x in q:
    try: st.append(int(rd(x)[0][9:12]))
    except Exception as e: st.append(repr(e))
rc=a.wait(6); check(f'shutdown finishes {waiting} waiting requests first', st==[200]*waiting and rc==0, f'exit after {time.time()-t0:.1f}s {[s for s in st if s!=200][:2]}'); lk.wait()

# A relay waiting for an upstream socket should be cancelled when its client leaves.
a=subprocess.Popen([BIN],env={**APP_ENV,'APP_DATABASE_URL':DB,'APP_LISTEN':f'127.0.0.1:{P}','APP_AI':f'http://127.0.0.1:{AI}/cancel'},stderr=subprocess.DEVNULL)
time.sleep(.5)
with conn(P) as s:
    s.sendall(ask)
    started=b''
    while b'start' not in started:
        d=s.recv(4096)
        if not d: break
        started+=d
check('client disconnect cancels a relay waiting upstream', b'start' in started and cancelled.wait(1))
a.send_signal(signal.SIGTERM); a.wait(6)

# A thousand clients must not take the descriptors that the database needs, whatever the usual soft limit.
import resource
a=subprocess.Popen([BIN],env={**APP_ENV,'APP_DATABASE_URL':DB,'APP_LISTEN':f'127.0.0.1:{P}'},stderr=subprocess.DEVNULL,preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE,(1024,resource.getrlimit(resource.RLIMIT_NOFILE)[1])))
time.sleep(.5); es=[conn(P) for _ in range(1200)]; [x.sendall(G('/api/events')) for x in es]; time.sleep(.5)
check('1200 live clients under a soft limit of 1024 descriptors leave the database reachable', (one(P,G('/api/notes')), one(P,G('/healthz')))==(200,200)); [x.close() for x in es]

# What a proxy could read differently is refused, and every reply has one meaning.
def whole(raw):
    with conn(P) as s:
        s.settimeout(3); s.sendall(raw); b=b''
        try:
            while d:=s.recv(65536): b+=d
        except TimeoutError: b+=b'<open>'
    return b
for name,raw in [('absolute target',b'GET http://y/ HTTP/1.1\r\nhost: x\r\n\r\n'),('fragment',b'GET /a#b?c HTTP/1.1\r\nhost: x\r\n\r\n'),('second host',b'GET / HTTP/1.1\r\nhost: x\r\nhost: y\r\n\r\n'),('missing host',b'GET / HTTP/1.1\r\nx: y\r\n\r\n')]:
    r=whole(raw); check(f'{name} refused, in CRLF lines', r.startswith(b'HTTP/1.1 400 ') and r.endswith(b'\r\n\r\n') and r.count(b'\n')==r.count(b'\r\n'), r[:20])
r=whole(b'GET /healthz HTTP/1.0\r\n\r\n'); check('HTTP/1.0 reply closes', r.endswith(b'\r\n\r\nok') and b'connection: close' in r)
with conn(P) as s:
    s.sendall(b'GET /api/events HTTP/1.0\r\n\r\n'); time.sleep(.2); r=s.recv(4096); check('a stream to HTTP/1.0 has no chunks', b'chunked' not in r and r.endswith(b'\r\n\r\n: ready\n\n'), r[-30:])
with conn(P) as s:
    s.sendall(b'POST /mcp HTTP/1.1\r\nhost: x\r\nexpect: 100-continue\r\ncontent-length: 2\r\nconnection: close\r\n\r\n'); r=s.recv(4096); check('Expect: 100-continue is answered', r==b'HTTP/1.1 100 Continue\r\n\r\n', r[:40])
a.send_signal(signal.SIGTERM); a.wait(6)
subprocess.run(['cargo','build','-q','-p','mote','--example','probe'],cwd=ROOT,check=True)
a=subprocess.Popen([ROOT+'/target/debug/examples/probe',f'127.0.0.1:{P}'],stdout=subprocess.PIPE,stderr=subprocess.DEVNULL); time.sleep(.2)
last=b'GET /last HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n'
for st in (204,304):
    r=whole(G(f'/status/{st}')+last); first,second=r.split(b'\r\n\r\n',1); check(f'a {st} has no body or length, so the next reply is found', second.startswith(b'HTTP/1.1 200 ') and b'content-length' not in first, second[:20])
stream_head=whole(b'GET /stream HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n').split(b'\r\n\r\n',1)[0].lower().split(b'\r\n')
check('one cache policy on a stream', [h for h in stream_head if h.startswith(b'cache-control:')] == [b'cache-control: no-store, no-transform'])
s=conn(P); s.sendall(G('/wait')); time.sleep(.1); s.close(); t=time.time()
while (l:=a.stdout.readline()) not in (b'left\n',b'stayed\n',b''): pass
check('work for a client that left is dropped at once', l==b'left\n' and time.time()-t<.3, l)
a.send_signal(signal.SIGTERM); a.wait(6)

# A separate listener exercises app-selected limits through the same public API as notes.
subprocess.run(['cargo', 'build', '-q', '-p', 'mote', '--example', 'limits'], cwd=ROOT, check=True)
a = subprocess.Popen([ROOT+'/target/debug/examples/limits', f'127.0.0.1:{P}'], env={**os.environ, **APP_ENV}, stderr=subprocess.DEVNULL)
try:
    for attempt in range(100):
        try:
            if one(P, G('/')) == 200: break
        except ConnectionRefusedError: time.sleep(.02)
    raw = lambda n: b'POST / HTTP/1.1\r\nhost: x\r\ncontent-length: %d\r\n\r\n' % n
    check('app body limit accepts exactly the limit', one(P, raw(32) + b'x'*32) == 200)
    check('app body limit rejects one byte over', one(P, raw(33)) == 413)
    for label, prefix in [('head', b'POST / HTTP/1.1\r\nhost: x\r\nx: '), ('body', raw(32))]:
        with conn(P) as s:
            started = time.monotonic()
            s.sendall(prefix)
            for _ in range(5):
                time.sleep(.1)
                s.sendall(b'x')
            s.settimeout(max(.01, 1 - (time.monotonic() - started)))
            try:
                h, _ = rd(s)
                elapsed = time.monotonic() - started
                check(f'total deadline applies to a trickled {label}', h.startswith(b'HTTP/1.1 408 ') and .55 <= elapsed < 1, f'{elapsed:.2f}s')
            except OSError as e: check(f'total deadline applies to a trickled {label}', False, repr(e))

    def sockets():
        count = 0
        for fd in os.listdir(f'/proc/{a.pid}/fd'):
            try: count += os.readlink(f'/proc/{a.pid}/fd/{fd}').startswith('socket:')
            except FileNotFoundError: pass  # The drain can close the descriptor during the scan.
        return count
    def closes_within(secs):
        at = time.monotonic() + secs
        while time.monotonic() < at:
            if sockets() == 1: return True
            time.sleep(.01)
        return False
    # Wait for the upload to finish without sending EOF from the remaining client.
    with conn(P) as s:
        s.sendall(raw(33)); h, _ = rd(s)
        check('rejection drain holds the read side open briefly', h.startswith(b'HTTP/1.1 413 ') and sockets() == 2)
        check('rejection drain has a time bound', closes_within(1.5))
    with conn(P) as s:
        s.sendall(raw(33)); rd(s)
        try: s.sendall(b'x'*(64 << 10))
        except ConnectionResetError: pass
        check('rejection drain ends in time for a client that goes on sending', closes_within(1.5))
finally:
    stop_app()
# Every request future is as large as the largest route. One connection stays open, so the listener keeps its state.
subprocess.run(['cargo', 'build', '-q', '-p', 'mote', '--example', 'large'], cwd=ROOT, check=True)
with open(ROOT+'/target/debug/examples/large', 'rb+') as f: os.fsync(f)  # Pages of a new file count as dirty until they are written.
a = subprocess.Popen([ROOT+'/target/debug/examples/large', f'127.0.0.1:{P}', '64'], stderr=subprocess.DEVNULL)
try:
    for attempt in range(100):
        try: held = conn(P); break
        except ConnectionRefusedError: time.sleep(.02)
    def stack(): return int(open(f'/proc/{a.pid}/smaps').read().split('[stack]')[1].split('Private_Dirty:')[1].split()[0])
    def settled(kb, stack_kb, most=8):
        t = time.time()
        while time.time() - t < most and (dirty() > kb or stack() > stack_kb): time.sleep(.2)
        return dirty(), stack()
    time.sleep(2.2); fresh, low = dirty(), stack()
    some = [conn(P) for _ in range(8)]
    for s in some: s.sendall(G('/rare'))
    replies = [rd(s)[1] for s in some]
    for s in some: s.close()
    held.sendall(G('/')); replies.append(rd(held)[1]); busy = dirty(), stack()
    kept = settled(fresh + 96, low + 8)
    check('a rare route with 64 KB of state costs an idle app nothing', replies == [b'rare']*8 + [b'small'] and kept[0] <= fresh + 96 and kept[1] <= low + 8, f'{(fresh, low)} KB and of that stack fresh, {busy} busy, {kept} quiet')
    held.close()
finally:
    stop_app()
# Uploads, forms, downloads and relays have a server and a script of their own.
if len(sys.argv) < 2 and subprocess.run([sys.executable, ROOT+'/bench/files.py']).returncode: failures.append('files.py')
if len(sys.argv) < 2 and subprocess.run([sys.executable, ROOT+'/bench/oauth.py']).returncode: failures.append('oauth.py')
# Standard error is a pipe that nobody reads. It is full after a few hundred requests.
a = subprocess.Popen([ROOT+'/target/debug/examples/limits', f'127.0.0.1:{P}'], env={**os.environ, **APP_ENV}, stderr=subprocess.PIPE)
try:
    for attempt in range(100):
        try:
            if one(P, G('/')) == 200: break
        except ConnectionRefusedError: time.sleep(.02)
    with conn(P) as s:
        s.sendall(G('/') * 3000); got = b''
        try:
            while got.count(b'HTTP/1.1 200') < 3000 and (more := s.recv(1 << 20)): got += more
        except OSError: pass
    check('a stuck log reader does not stop the app', got.count(b'HTTP/1.1 200') == 3000, got.count(b'HTTP/1.1 200'))
    with conn(P) as s:
        s.sendall(G('/panic'))
        try: closed = s.recv(1) == b''
        except OSError: closed = False
    try: ok = one(P, G('/')) == 200
    except OSError: ok = False
    check('nor does a panic message', closed and ok)
    os.read(a.stderr.fileno(), 1 << 20)
    ok = one(P, G('/')); told = os.read(a.stderr.fileno(), 1 << 20).decode().splitlines()
    told = [l for l in map(json.loads, told[-2:]) if l['msg'] == 'log lines dropped']
    check('it is told how many log lines were dropped', len(told) == 1 and 2000 < told[0]['lines'] < 3000, told)
finally:
    stop_app()
def restart_database_under_load():
    # Use a private cluster. The shared test PostgreSQL must stay up for other runs.
    port=P+2
    image=subprocess.check_output(['podman','inspect','--format','{{.ImageName}}','leanlab-pg'],text=True).strip()
    db=subprocess.check_output(['podman','run','--pull=never','-d','--network','host',
        '-e','POSTGRES_PASSWORD=lab','-e',f'POSTGRES_DB={NAME}',image,'-p',str(port)],text=True).strip()
    finished=threading.Event()
    online=threading.Event()
    lost=threading.Event()
    app=None
    clients=[]
    def command(*args):
        subprocess.run(['podman',*args,db],check=True,stdout=subprocess.DEVNULL)
    def until(f, secs=12):
        end=time.monotonic()+secs
        while time.monotonic()<end:
            if f(): return True
            time.sleep(.05)
        return False
    def ready():
        return subprocess.run(['podman','exec',db,'pg_isready','-h','127.0.0.1','-p',str(port)],stdout=subprocess.DEVNULL).returncode==0
    def load():
        while not finished.is_set():
            try: status=one(P,G('/api/notes'))
            except OSError: status=0
            if status==200: online.set()
            else: lost.set()
            finished.wait(.02)
    try:
        if not until(ready): raise RuntimeError('private PostgreSQL did not start')
        app=subprocess.Popen([BIN],env={**APP_ENV,'APP_DATABASE_URL':DB.replace(':55432/',f':{port}/'),
            'APP_LISTEN':f'127.0.0.1:{P}'},stderr=subprocess.DEVNULL)
        clients=[threading.Thread(target=load) for _ in range(max(4, LOOPS*4))]
        for client in clients: client.start()
        if not online.wait(8): raise RuntimeError('notes did not reach private PostgreSQL')
        lost.clear()
        command('stop','-t','0')
        was_down=subprocess.check_output(['podman','inspect','--format','{{.State.Running}}',db],text=True).strip()=='false'
        during=one(P,G('/healthz'))==200
        online.clear()
        command('start')
        check('PostgreSQL restarts under load and reads resume', was_down and during and online.wait(12),
            'some reads failed while it was down' if lost.is_set() else 'no failed reads observed')
        check('PostgreSQL reads stay healthy after recovery', all(one(P,G('/api/notes'))==200 for _ in range(20)))
    finally:
        finished.set()
        for client in clients: client.join()
        if app is not None and app.poll() is None:
            app.terminate()
            try: app.wait(6)
            except subprocess.TimeoutExpired: app.kill(); app.wait()
        command('rm','-f','-v')

restart_database_under_load()
if subprocess.run([sys.executable, ROOT+'/bench/limits.py', BIN, 'process_state']).returncode:
    failures.append('process-wide sign-in and rate limit')
sys.exit(bool(failures))
