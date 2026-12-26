"""registrations.py [seconds]: what a flood of registrations does to somebody else, without and with the limit per address.

This script is the proxy: it writes X-Forwarded-For. 400 connections send 5 registrations a second each, all from one
address, or each from its own, or each request from a new one. Meanwhile new visitors register, two a second, and
somebody reads a page of one query. Every run has a new process, and 5,000 clients in the database.
MOTE_OAUTH_PG and MOTE_DB as for oauth.py. MOTE_LAB=<binary> runs another build, without the limit."""
import http.client, os, re, socket, subprocess, sys, threading, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BOX, PORT, PASSWORD = os.environ.get('MOTE_OAUTH_PG', 'leanlab-pg 55432 lab').split(); DB = os.environ.get('MOTE_DB', 'lab') + '_registrations'
P = int(os.environ.get('MOTE_PORT', '9950')) + 32; SECS = float(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1] != 'flood' else 10
BODY = b'{"redirect_uris":["https://client.example/cb"]}'
def psql(q, db=DB): return subprocess.run(['podman', 'exec', '-e', 'PGPASSWORD=' + PASSWORD, BOX, 'psql', '-h', '127.0.0.1', '-p', PORT, '-U', 'postgres', db, '-Atqc', q], capture_output=True, text=True, check=True).stdout.strip()
def request(address): return b'POST /register HTTP/1.1\r\nhost: x\r\nx-forwarded-for: %s\r\ncontent-type: application/json\r\ncontent-length: %d\r\n\r\n' % (address.encode(), len(BODY)) + BODY
def ask(s, address):
    s.sendall(request(address)); b = b''
    while b'\r\n\r\n' not in b: b += s.recv(4096) or sys.exit('closed')
    head, rest = b.split(b'\r\n\r\n', 1); n = int(re.search(rb'content-length: (\d+)', head)[1])
    while len(rest) < n: rest += s.recv(4096)
    return int(head[9:12])

def flood(kind):
    """In a process of its own, so that Python's lock does not slow the others here."""
    got = {}; end = time.time() + SECS_FLOOD
    def one(i):
        s = socket.create_connection(('127.0.0.1', P)); n = 0; time.sleep(i / 2000)
        while time.time() < end:
            n += 1; st = ask(s, {'one address': '198.51.100.7', '400 addresses': f'10.1.{i >> 8}.{i & 255}', 'a new address each time': f'11.{n & 255}.{i >> 8}.{i & 255}'}[kind]); got[st] = got.get(st, 0) + 1; time.sleep(.2)
    ts = [threading.Thread(target=one, args=(i,)) for i in range(400)]; [t.start() for t in ts]; [t.join() for t in ts]; print('   flood:', dict(sorted(got.items())))

def percent(v): v.sort(); return f'p50 {v[len(v) // 2]:.1f} p99 {v[len(v) * 99 // 100]:.1f} max {v[-1]:.1f} ms'
def run(binary, limit, kind):
    psql('truncate mote_oauth_clients cascade'); psql("insert into mote_oauth_clients (id, issuer, name, redirects, refresh, created_at) select 'seed-'||i, 'http://localhost:%d', 'x', array['https://c.example/'], false, now() - interval '5 minutes' from generate_series(1,5000) i; analyze" % P)
    app = start(binary, limit); f = None
    try:
        if kind: f = subprocess.Popen([sys.executable, os.path.abspath(__file__), 'flood', kind, str(SECS + 2)]); time.sleep(1.5)
        end = time.time() + SECS; reads, writes, ok = [], [], []
        def read():
            c = http.client.HTTPConnection('127.0.0.1', P, timeout=30)
            while time.time() < end: t = time.time(); c.request('GET', '/read'); c.getresponse().read(); reads.append((time.time() - t) * 1000); time.sleep(.005)
        t = threading.Thread(target=read); t.start(); n = 0; s = socket.create_connection(('127.0.0.1', P))
        while time.time() < end: n += 1; b = time.time(); ok.append(ask(s, f'192.0.2.{n}') == 201); writes.append((time.time() - b) * 1000); time.sleep(.5)
        t.join(); f and f.wait()
        print(f'   new visitors registered: {sum(ok)} of {len(ok)}, {percent(writes)}\n   page of one query: {percent(reads)}', flush=True)
    finally: app.terminate(); app.wait()
def start(binary, limit):
    if not socket.socket().connect_ex(('127.0.0.1', P)): sys.exit(f'port {P} is taken')
    app = subprocess.Popen([binary, f'127.0.0.1:{P}', f'http://localhost:{P}', f'postgres://postgres:{PASSWORD}@127.0.0.1:{PORT}/{DB}', '4', *(['x-forwarded-for', '1'] if limit else [])], stderr=subprocess.DEVNULL)
    while socket.socket().connect_ex(('127.0.0.1', P)): time.sleep(.01)
    return app

if sys.argv[1:2] == ['flood']: SECS_FLOOD = float(sys.argv[3]); flood(sys.argv[2]); sys.exit()
new = ROOT + '/target/release/examples/lab'; old = os.environ.get('MOTE_LAB', new)
psql(f'drop database if exists {DB} with (force)', 'postgres'); psql(f'create database {DB}', 'postgres')
try:
    a = start(new, True); a.terminate(); a.wait()  # The migrations.
    for name, binary, limit in (('without the limit', old, False), ('with the limit', new, True)):
        for kind in (None, 'one address', '400 addresses', 'a new address each time'): print(f'{name}, flood from: {kind or "nobody"}', flush=True); run(binary, limit, kind)
finally: psql(f'drop database if exists {DB} with (force)', 'postgres')
