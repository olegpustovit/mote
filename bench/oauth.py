"""oauth.py [seconds]: attacks on the OAuth server, against two copies of crates/mote-auth/examples/lab.rs on one database.

Many clients race for one code, one refresh token and one consent. Requests with one part swapped for that of another
client or person must fail. Random requests must never give a 5xx. At the end no secret is in a log or the database.
Uses the PostgreSQL of the tests (podman container leanlab-pg) with a database of its own, MOTE_DB + '_oauth'.
MOTE_OAUTH_PG=<container> <port> <password> chooses another."""
import hashlib, http.client, json, os, random, re, socket, subprocess, sys, threading, time, urllib.parse as U
from concurrent.futures import ThreadPoolExecutor
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
P = int(os.environ.get('MOTE_PORT', '9950')) + 30; PUBLIC = f'http://localhost:{P}'; PORTS = (P, P + 1)
BOX, PORT, PASSWORD = os.environ.get('MOTE_OAUTH_PG', 'leanlab-pg 55432 lab').split(); DB = os.environ.get('MOTE_DB', 'lab') + '_oauth'
SECS = float(sys.argv[1]) if len(sys.argv) > 1 else 5
R = random.Random(int(os.environ.get('SEED', '7'))); failures = []; secrets = set(); many = ThreadPoolExecutor(16)
def check(name, ok, info=''):
    print(('PASS ' if ok else 'FAIL ') + name, info, flush=True); ok or failures.append(name)
def psql(q, db=DB, tool=('psql', '-Atqc')):
    return subprocess.run(['podman', 'exec', '-e', 'PGPASSWORD=' + PASSWORD, BOX, tool[0], '-h', '127.0.0.1', '-p', PORT, '-U', 'postgres', db, *tool[1:], *([q] if q else [])], capture_output=True, text=True).stdout
def ask(method, path, body=None, headers=(), port=None):
    c = http.client.HTTPConnection('127.0.0.1', port or R.choice(PORTS), timeout=20)
    try: c.request(method, path, body, dict(headers)); r = c.getresponse(); return r.status, r.headers, r.read()
    finally: c.close()
def form(path, fields, headers=()): return ask('POST', path, U.urlencode(fields), {'content-type': 'application/x-www-form-urlencoded', **dict(headers)})
def token(fields):
    st, _, b = form('/token', fields); d = json.loads(b); secrets.update(d[k] for k in ('access_token', 'refresh_token') if k in d); return st, d
def me(t):
    st, _, b = ask('GET', '/me', headers={'authorization': 'Bearer ' + t}); return b.decode() if st == 200 else st
def sign_in(who): c = ask('GET', '/login?as=' + who)[1]['set-cookie'].split(';')[0]; secrets.add(c.split('=', 1)[1]); return c

class Client:
    def __init__(s, redirect='https://client.example/cb'):
        s.redirect = redirect; st, _, b = ask('POST', '/register', json.dumps({'redirect_uris': [redirect], 'grant_types': ['authorization_code', 'refresh_token']}), {'content-type': 'application/json'}); assert st == 201, (st, b); s.id = json.loads(b)['client_id']
    def ask(s, proof, **more):
        ch = __import__('base64').urlsafe_b64encode(hashlib.sha256(proof.encode()).digest()).rstrip(b'=').decode()
        return {'client_id': s.id, 'redirect_uri': s.redirect, 'code_challenge': ch, 'code_challenge_method': 'S256', 'response_type': 'code', 'scope': 'tools', 'resource': PUBLIC + '/mcp', 'state': 's t/é&=' + str(R.random()), **more}
    def page(s, cookie, proof):
        q = s.ask(proof); st, _, b = ask('GET', '/authorize?' + U.urlencode(q), headers={'cookie': cookie}); assert st == 200, (st, b)
        n = re.search(rb'name=consent value="([^"]+)"', b)[1].decode(); secrets.add(n); return {'client_id': s.id, 'consent': n, 'decision': 'allow'}, q
    def decide(s, cookie, fields, origin=PUBLIC): return form('/authorize', fields, {'cookie': cookie, 'origin': origin})
    def code(s, cookie, proof):
        fields, q = s.page(cookie, proof); st, h, b = s.decide(cookie, fields); assert st == 303, (st, b)
        back = dict(U.parse_qsl(U.urlsplit(h['location']).query)); assert (back['state'], back['iss']) == (q['state'], PUBLIC); secrets.add(back['code'])
        return {'grant_type': 'authorization_code', 'client_id': s.id, 'code': back['code'], 'code_verifier': proof, 'redirect_uri': s.redirect, 'resource': PUBLIC + '/mcp'}
    def renew(s, t): return {'grant_type': 'refresh_token', 'client_id': s.id, 'refresh_token': t, 'resource': PUBLIC + '/mcp'}
def proof(): p = ''.join(R.choices('abcdefghijklmnopqrstuvwxyzABCDEF0123456789-._~', k=64)); secrets.add(p); return p
def race(jobs):
    """All at the same moment."""
    gate = threading.Barrier(len(jobs)); return list(many.map(lambda f: (gate.wait(), f())[1], jobs))

def races(a, alice):
    n = 0; until = time.time() + SECS; seen = {'code': [], 'refresh': [], 'consent': [], 'revoke': []}
    while time.time() < until:
        n += 1
        grant = a.code(alice, proof()); got = race([lambda: token(grant)] * 16); good = [d for st, d in got if st == 200]
        seen['code'].append(len(good) == 1 and me(good[0]['access_token']) == 401)
        t = token(a.code(alice, proof()))[1]; got = race([lambda: token(a.renew(t['refresh_token']))] * 16); pairs = {(d.get('access_token'), d.get('refresh_token')) for st, d in got if st == 200}
        new = got[0][1]; one = len(pairs) == 1 and all(st == 200 for st, _ in got) and me(new['access_token']) == 'alice'
        later = token(a.renew(new['refresh_token']))[1]; reuse = token(a.renew(t['refresh_token']))[0]
        seen['refresh'].append(one and reuse == 400 and me(later['access_token']) == 401)
        p = proof(); fields, _ = a.page(alice, p); got = race([lambda: a.decide(alice, fields)] * 16); codes = {U.parse_qs(U.urlsplit(x[1]['location']).query)['code'][0] for x in got if x[0] == 303}; secrets.update(codes)
        # Redeemed, because an answered page counts as open for 10 s, and a person can have 64 of them at one client.
        seen['consent'].append([x[0] for x in got] == [303] * 16 and len(codes) == 1 and token({'grant_type': 'authorization_code', 'client_id': a.id, 'code': codes.pop(), 'code_verifier': p, 'redirect_uri': a.redirect, 'resource': PUBLIC + '/mcp'})[0] == 200)
        t = token(a.code(alice, proof()))[1]; got = race([lambda: form('/revoke', {'client_id': a.id, 'token': t['refresh_token']})] + [lambda: token(a.renew(t['refresh_token']))] * 7)
        seen['revoke'].append(got[0][0] == 200 and me(t['access_token']) == 401 and all(me(d['access_token']) == 401 for st, d in got[1:] if st == 200))
    check('16 clients redeem one code: one gets tokens, and the replay revokes them', all(seen['code']), f'{n} rounds')
    check('16 clients renew one token: all get the same pair, and reuse after that revokes it', all(seen['refresh']), f'{n} rounds')
    check('16 clicks on one consent all get the same single code', all(seen['consent']), f'{n} rounds')
    check('nothing outlives a revocation that races with renewals', all(seen['revoke']), f'{n} rounds')

def swaps(a, b, alice, bob):
    wrong = []; tried = 0
    other = b.code(bob, proof()); others = token(b.code(bob, proof()))[1]
    def refused(what, fields, good):
        nonlocal tried
        tried += 1; st, d = token(fields); (st, set(d)) == (400, {'error'}) or wrong.append((what, st))
    for _ in range(3):
        grant = a.code(alice, proof()); t = token(a.code(alice, proof()))[1]
        for k in grant:
            for v in {other[k], '', 'x' * 43, grant[k][:-1], grant[k] + 'A', grant[k].swapcase()} - {grant[k]}: refused(k, {**grant, k: v}, grant)
            if k not in ('redirect_uri', 'resource'): refused('without ' + k, {x: y for x, y in grant.items() if x != k}, grant)
        ren = a.renew(t['refresh_token'])
        for k in ren:
            for v in {b.renew(others['refresh_token'])[k], '', t['access_token'], ren[k][:-1], ren[k] + 'A'} - {ren[k]}: refused(k, {**ren, k: v}, ren)
        for secret in (t['refresh_token'], grant['code'], grant['code_verifier']): me(secret) == 401 or wrong.append(('bearer', secret[:4]))
        fields, _ = a.page(alice, proof())
        for cookie, f, o in ((bob, fields, PUBLIC), ('x=1', fields, PUBLIC), (alice, {**fields, 'client_id': b.id}, PUBLIC), (alice, fields, 'http://evil.example'), (alice, fields, 'null'), (alice, fields, PUBLIC + '.evil.example'), (alice, {**fields, 'decision': 'ok'}, PUBLIC)):
            tried += 1; st, h, _ = a.decide(cookie, f, o); (st in (400, 403) and 'location' not in h) or wrong.append(('consent', st))
        # Whatever failed has not spent what was good, which may leave out the resource: there is only one.
        lone = lambda x: {k: v for k, v in x.items() if k != 'resource'}
        token(lone(grant))[0] == 200 or wrong.append(('code spent', 0)); token(lone(ren))[0] == 200 or wrong.append(('refresh token spent', 0)); a.decide(alice, fields)[0] == 303 or wrong.append(('consent spent', 0))
    check('no part of a request can be swapped for another', not wrong, f'{tried} tried {wrong[:3]}')

def noise(a, alice):
    """Random requests from the right pieces."""
    n = 0; bad = []; codes = {}; until = time.time() + SECS; paths = ['/register', '/authorize', '/token', '/revoke', '/login', '/.well-known/oauth-authorization-server']
    junk = ['', '\0', '%00', '%', '%zz', '\r\nset-cookie: x=1', 'x' * 5000, '\u202e', '\U0010ffff', "'; drop table mote_oauth_clients; --", '&client_id=x', '=', '\ud7ff', '-1', '9' * 40, 'null', '[]', '{}', 'https://evil.example/', '//evil.example', '/authorize?x=1']
    texts = [json.dumps({'redirect_uris': ['https://client.example/cb'], 'client_name': 'x', 'grant_types': ['authorization_code']}), '[' * 4000, '{"redirect_uris":' * 300, '{"redirect_uris":[' + '"https://a.example/",' * 300 + ']}', '{"redirect_uris":["https://a.example/"],"redirect_uris":[]}', '{"client_name":"\\u0000","redirect_uris":["https://a.example/"]}', '{"client_name":"\\ud800","redirect_uris":["https://a.example/"]}']
    def one(r):
        nonlocal n
        while time.time() < until:
            q = a.ask('p' * 43); q.update(grant_type=r.choice(['authorization_code', 'refresh_token']), code='A' * 43, code_verifier='p' * 43, refresh_token='B' * 43, consent='C' * 43, decision='allow', token='D' * 43, return_to='/authorize?a=b')
            for _ in range(r.randrange(4)): q[r.choice(list(q))] = r.choice(junk)
            raw = U.urlencode(list(q.items()) * r.choice([1, 1, 1, 2]))
            if r.random() < .3: at = r.randrange(len(raw)); raw = raw[:at] + r.choice(['%', '%0', '&', '=', '+', '#', '%c3', '%ff']) + raw[at + 1:]
            path = r.choice(paths); body = r.choice(texts) if path == '/register' else raw; headers = {'cookie': r.choice([alice, 'x', '__Host-session=' + 'A' * 43]), 'origin': r.choice([PUBLIC, 'null', 'x']), 'content-type': r.choice(['application/x-www-form-urlencoded', 'application/json', 'text/plain'])}
            if r.random() < .5: path = path + '?' + ''.join(c if 32 < ord(c) < 127 else U.quote(c) for c in raw)
            try: st, h, b = ask(r.choice(['GET', 'POST', 'POST', 'PUT']), path, body.encode(), headers, r.choice(PORTS))
            except ConnectionError: continue  # Refused before all of it was sent.
            except Exception as e: bad.append((path[:40], repr(e))); continue
            n += 1; codes[st] = codes.get(st, 0) + 1
            to = h.get('location', '/')
            if st >= 500 or not to.startswith(('/authorize?', '/login?return_to=%2Fauthorize%3F', '/healthz')) and to != '/' or 'x=1' in str(h.get('set-cookie')): bad.append((path[:40], st, to[:60]))
    ts = [threading.Thread(target=one, args=(random.Random(R.random()),)) for _ in range(8)]; [t.start() for t in ts]; [t.join() for t in ts]
    check('random requests: no 5xx, no redirect to elsewhere, no header of theirs', not bad and n > 100, f'{n} requests {dict(sorted(codes.items()))} {bad[:3]}')

def main():
    subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-auth', '--features', 'server', '--example', 'lab'], cwd=ROOT, check=True)
    psql(f'drop database if exists {DB} with (force)', 'postgres'); psql(f'create database {DB}', 'postgres'); logs = []; apps = []
    try:
        for port in PORTS:
            # The engine shares its port, so an old copy would answer a part of the requests.
            if not socket.socket().connect_ex(('127.0.0.1', port)): sys.exit(f'port {port} is taken; MOTE_PORT chooses others')
            log = open(f'/tmp/mote-oauth-{port}.log', 'w+'); logs.append(log)
            apps.append(subprocess.Popen([ROOT + '/target/release/examples/lab', f'127.0.0.1:{port}', PUBLIC, f'postgres://postgres:{PASSWORD}@127.0.0.1:{PORT}/{DB}', '4'], stderr=log))
            for _ in range(500):
                try: socket.create_connection(('127.0.0.1', port)).close(); break
                except OSError: time.sleep(.01)
        a, b = Client(), Client('http://127.0.0.1:9/cb'); alice, bob = sign_in('alice'), sign_in('bob')
        races(a, alice); swaps(a, b, alice, bob); noise(a, alice)
        check('both copies still run', all(p.poll() is None for p in apps) and all(ask('GET', '/read', port=p)[0] == 200 for p in PORTS))
        dump = psql('', tool=('pg_dump', '--data-only')); text = dump + ''.join((l.seek(0), l.read())[1] for l in logs)
        # As hex too, because that is how bytea is written.
        found = [s for s in R.sample(sorted(secrets), min(3000, len(secrets))) if s in text or s.encode().hex() in text]; check('no code, token, cookie or proof is in a log or the database', a.id in dump and hashlib.sha256(bob.split('=', 1)[1].encode()).hexdigest() in dump and not found, f'{len(secrets)} secrets, {len(text) >> 10} KB searched, {len(found)} found')
    finally:
        for p in apps: p.terminate()
        for p in apps: p.wait(10)
        psql(f'drop database if exists {DB} with (force)', 'postgres'); [os.remove(l.name) for l in logs]
    sys.exit(bool(failures))
main()
