"""Do Caddy, nginx and HAProxy agree with mote on where every request and reply ends?

Each case goes to the app through each proxy as raw bytes, past a relay that records what the proxy
sent and when it stopped sending. The app says how it read each request. After every case numbered
requests check that each client still gets its own reply. Needs podman; local processes only."""
import json, os, socket, subprocess, sys, tempfile, threading, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASE = int(os.environ.get('MOTE_PORT', '9950'))
APP, RELAY = BASE + 1, BASE + 2
PROXIES = {'caddy': BASE + 3, 'nginx-1.1': BASE + 4, 'nginx-1.0': BASE + 5, 'haproxy': BASE + 6}
bad = []

# The relay: one line of history per upstream connection.
class Link:
    def __init__(self, c):
        self.sent, self.back, self.closed, self.reset = b'', b'', None, False
        self.c, self.s = c, socket.create_connection(('127.0.0.1', APP))
        threading.Thread(target=self.up, daemon=True).start(); threading.Thread(target=self.down, daemon=True).start()
    def up(self):
        try:
            while d := self.c.recv(65536): self.sent += d; self.s.sendall(d)
        except OSError: self.reset = True
        self.closed = time.time()
        try: self.s.shutdown(socket.SHUT_WR)
        except OSError: pass
    def down(self):
        try:
            while d := self.s.recv(65536): self.back += d; self.c.sendall(d); self.after = self.closed
        except OSError: pass
        try: self.c.shutdown(socket.SHUT_WR)
        except OSError: pass
links = []
def relay():
    l = socket.create_server(('127.0.0.1', RELAY))
    while True: links.append(Link(l.accept()[0]))

seen = []
def app_lines(p):
    for line in p.stdout: seen.append(line.decode().rstrip() if line[:1] != b'[' else json.loads(line))

def config(d):
    up = f'127.0.0.1:{RELAY}'
    open(d + '/Caddyfile', 'w').write('{\n admin off\n auto_https off\n persist_config off\n}\nhttp://:%d {\n bind 127.0.0.1\n reverse_proxy %s\n}\n' % (PROXIES['caddy'], up))
    server = lambda port, v, ka: 'server { listen 127.0.0.1:%d; underscores_in_headers on; ignore_invalid_headers off; location / { proxy_pass http://%s; proxy_http_version %s; proxy_set_header Connection "%s"; proxy_next_upstream off; proxy_buffering off; } }' % (port, 'app', v, '' if ka else 'close')
    open(d + '/nginx.conf', 'w').write('worker_processes 1; pid /tmp/n.pid; error_log stderr warn; events {} http { access_log off; upstream app { server %s; keepalive 4; } %s %s }' % (up, server(PROXIES['nginx-1.1'], '1.1', True), server(PROXIES['nginx-1.0'], '1.0', False)))
    open(d + '/haproxy.cfg', 'w').write('defaults\n mode http\n timeout connect 2s\n timeout client 10s\n timeout server 10s\n option http-keep-alive\n http-reuse always\nlisten a\n bind 127.0.0.1:%d\n server s %s\n' % (PROXIES['haproxy'], up))

def reply(s, method='GET', first=b''):
    """One final reply as (status, body, rest), read as strictly as a careful client does."""
    b = first
    def more():
        nonlocal b
        d = s.recv(65536)
        if not d: raise EOFError(repr(b[:80]))
        b += d
    while True:
        while b'\r\n\r\n' not in b: more()
        head, b = b.split(b'\r\n\r\n', 1)
        if b'\n' in head.replace(b'\r\n', b''): raise ValueError(f'bare LF {head!r}')
        st = int(head[9:12])
        if st >= 200: break
    h = {l.split(b':', 1)[0].lower(): l.split(b':', 1)[1].strip() for l in head.split(b'\r\n')[1:]}
    if method == 'HEAD' or st in (204, 304): return st, b'', b
    if h.get(b'transfer-encoding') == b'chunked':
        body = b''
        while True:
            while b'\r\n' not in b: more()
            n, b = b.split(b'\r\n', 1); n = int(n, 16)
            while len(b) < n + 2: more()
            body += b[:n]; b = b[n + 2:]
            if not n: return st, body, b
    if b'content-length' in h:
        n = int(h[b'content-length'])
        while len(b) < n: more()
        return st, b[:n], b[n:]
    try:
        while True: more()
    except EOFError: return st, b, b''

def client(port):
    s = socket.create_connection(('127.0.0.1', port)); s.settimeout(3); return s
count = 0
def canaries(name, proxy, n=6):
    global count
    want = len([x for x in seen if x[1] == '/canary']) + n; before = len(bad)
    for _ in range(n):
        count += 1; me = f'c{count}'
        try:
            with client(PROXIES[proxy]) as s:
                s.sendall(f'GET /canary?{me} HTTP/1.1\r\nHost: x\r\nX-Id: {me}\r\n\r\n'.encode()); st, body, rest = reply(s)
            if st != 200 or json.loads(body)[3] != me or rest: bad.append(f'{proxy}: after {name}: {me} got {st} {body[:90]!r}')
        except (OSError, EOFError, ValueError) as e: bad.append(f'{proxy}: after {name}: {me} {e!r}')
    while len(bad) == before and len([x for x in seen if x[1] == '/canary']) < want: time.sleep(.005)

R = lambda line, *h, body=b'': ('\r\n'.join([line, 'Host: x', *h]) + '\r\n\r\n').encode('latin1') + body
G = R('GET /second HTTP/1.1', 'X-Id: second')
long = 'a' * 7000
CASES = {
    'plain': R('GET /a?b=c HTTP/1.1'), 'pipelined': G * 3, 'body then request': R('POST /p HTTP/1.1', 'Content-Length: 3', body=b'abc') + G,
    'chunked body': R('POST /p HTTP/1.1', 'Transfer-Encoding: chunked', body=b'3\r\nabc\r\n0\r\n\r\n') + G,
    'chunk extensions and trailer': R('POST /p HTTP/1.1', 'Transfer-Encoding: chunked', 'Trailer: T', body=b'3;x=y\r\nabc\r\n0\r\nT: 1\r\n\r\n') + G,
    'length and chunked': R('POST /p HTTP/1.1', 'Content-Length: 4', 'Transfer-Encoding: chunked', body=b'1\r\nZ\r\n0\r\n\r\n') + G,
    'two equal lengths': R('POST /p HTTP/1.1', 'Content-Length: 3', 'Content-Length: 3', body=b'abc') + G,
    'two lengths': R('POST /p HTTP/1.1', 'Content-Length: 3', 'Content-Length: 0', body=b'abc') + G,
    'length list': R('POST /p HTTP/1.1', 'Content-Length: 3, 3', body=b'abc') + G, 'signed length': R('POST /p HTTP/1.1', 'Content-Length: +3', body=b'abc') + G,
    'length with zeros': R('POST /p HTTP/1.1', 'Content-Length: 0003', body=b'abc') + G, 'space before colon': R('POST /p HTTP/1.1', 'Content-Length : 3', body=b'abc') + G,
    'underscore length': R('POST /p HTTP/1.1', 'Content_Length: 3', body=b'abc') + G, 'length in connection': R('POST /p HTTP/1.1', 'Connection: content-length', 'Content-Length: 3', body=b'abc') + G,
    'odd transfer coding': R('POST /p HTTP/1.1', 'Transfer-Encoding: xchunked', 'Content-Length: 3', body=b'abc') + G,
    'coding after tab': R('POST /p HTTP/1.1', 'Transfer-Encoding:\tchunked', body=b'0\r\n\r\n') + G, 'coding with \\x0b': R('POST /p HTTP/1.1', 'Transfer-Encoding: \x0bchunked', 'Content-Length: 5', body=b'0\r\n\r\n') + G,
    'coding split by folding': R('POST /p HTTP/1.1', 'Transfer-Encoding:\r\n chunked', body=b'0\r\n\r\n') + G,
    'folded header': R('GET /a HTTP/1.1', 'X-A: b\r\n c') + G, 'folded length': R('POST /p HTTP/1.1', 'X-A: b\r\n Content-Length: 3', body=b'abc') + G,
    'bare LF': b'GET /a HTTP/1.1\nHost: x\n\n' + G, 'bare LF in a value': R('POST /p HTTP/1.1', 'X-A: b\nContent-Length: 3', body=b'abc') + G,
    'bare CR in a value': R('GET /a HTTP/1.1', 'X-A: b\rX-B: c') + G, 'NUL in a value': R('GET /a HTTP/1.1', 'X-A: b\0c') + G, 'byte above 127': R('GET /a HTTP/1.1', 'X-A: \xe9\xff') + G,
    'LF chunk lines': R('POST /p HTTP/1.1', 'Transfer-Encoding: chunked', body=b'3\nabc\n0\n\n') + G, 'empty lines first': b'\r\n\r\n' + G,
    'two hosts': b'GET /a HTTP/1.1\r\nHost: x\r\nHost: y\r\n\r\n' + G, 'no host': b'GET /a HTTP/1.1\r\n\r\n' + G, 'empty host': b'GET /a HTTP/1.1\r\nHost:\r\n\r\n' + G, 'odd host': b'GET /a HTTP/1.1\r\nHost: a@b/c\r\n\r\n' + G,
    'absolute form': R('GET http://y/a?b HTTP/1.1') + G, 'asterisk': R('OPTIONS * HTTP/1.1') + G, 'asterisk with GET': R('GET * HTTP/1.1') + G, 'no slash': R('GET a HTTP/1.1') + G,
    'connect': R('CONNECT x:80 HTTP/1.1') + G, 'fragment': R('GET /a#b?c HTTP/1.1') + G, 'two slashes': R('GET //a//b HTTP/1.1') + G, 'dots': R('GET /a/../b/./c HTTP/1.1') + G,
    'encoded slash and dots': R('GET /a%2fb/%2e%2e/c%20d HTTP/1.1') + G, 'encoded newline': R('GET /a%0d%0aX:%20y HTTP/1.1') + G, 'broken escape': R('GET /a%zz%2 HTTP/1.1') + G,
    'raw quote and braces': R('GET /a"<>{}|\\^b HTTP/1.1') + G, 'UTF-8 path': b'GET /\xc3\xa9 HTTP/1.1\r\nHost: x\r\n\r\n' + G, 'not UTF-8 path': b'GET /\xff HTTP/1.1\r\nHost: x\r\n\r\n' + G, 'space in path': R('GET /a b HTTP/1.1') + G,
    'long target': R(f'GET /{long} HTTP/1.1') + G, 'longer target': R(f'GET /{long * 2} HTTP/1.1') + G, 'long header': R('GET /a HTTP/1.1', f'X-A: {long}') + G, 'three long headers': R('GET /a HTTP/1.1', *[f'X-{i}: {long}' for i in range(3)]) + G,
    '60 headers': R('GET /a HTTP/1.1', *[f'X-{i}: 1' for i in range(60)]) + G, 'lowercase method': R('get /a HTTP/1.1') + G, 'odd method': R('M-SEARCH /a HTTP/1.1') + G,
    'version 1.0': R('GET /a HTTP/1.0'), 'version 1.0 keep-alive': R('GET /a HTTP/1.0', 'Connection: keep-alive') + G, 'version 1.2': R('GET /a HTTP/1.2') + G, 'version 0.9': b'GET /a\r\n',
    'expect with body': R('POST /p HTTP/1.1', 'Expect: 100-continue', 'Content-Length: 3', body=b'abc') + G, 'expect a refusal': R('POST /p HTTP/1.1', 'Expect: 100-continue', 'Content-Length: 2000000'), 'odd expectation': R('POST /p HTTP/1.1', 'Expect: x', 'Content-Length: 3', body=b'abc') + G,
    'GET with body': R('GET /a HTTP/1.1', 'Content-Length: 3', body=b'abc') + G, 'body is a request': R('GET /a HTTP/1.1', f'Content-Length: {len(G)}', body=G) + G,
    'upgrade websocket': R('GET /a HTTP/1.1', 'Connection: Upgrade', 'Upgrade: websocket', 'Sec-WebSocket-Version: 13', 'Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==') + G, 'upgrade h2c': R('GET /a HTTP/1.1', 'Connection: Upgrade, HTTP2-Settings', 'Upgrade: h2c', 'HTTP2-Settings: AAMAAABkAARAAAAAAAIAAAAA') + G, 'h2 preface': b'PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n',
    'HEAD': R('HEAD /a HTTP/1.1') + G, 'HEAD of a stream': R('HEAD /stream HTTP/1.1'), 'stream': R('GET /stream HTTP/1.1') + G, 'stream over 1.0': R('GET /stream HTTP/1.0'),
    '204': R('GET /status/204 HTTP/1.1') + G, '304': R('GET /status/304 HTTP/1.1') + G, 'HEAD 204': R('HEAD /status/204 HTTP/1.1') + G, '205': R('GET /status/205 HTTP/1.1') + G, '101 from the app': R('GET /status/101 HTTP/1.1') + G, '500': R('GET /status/500 HTTP/1.1') + G, 'too large': R('POST /p HTTP/1.1', 'Content-Length: 1048577', body=b'x' * 1048577),
    'unfinished body': R('POST /p HTTP/1.1', 'Content-Length: 30', body=b'abc'), 'body too long': R('POST /p HTTP/1.1', 'Content-Length: 2', body=b'abc'),
}
def upstream(ls, marks):
    """The requests a careful reader finds in what the proxy sent, as (method, target, body)."""
    out = []
    for l, m in zip(ls, marks):
        b = l.sent[m:]
        while b'\r\n\r\n' in b:
            head, rest = b.split(b'\r\n\r\n', 1); method, target, _ = head.split(b'\r\n')[0].split(b' ')
            h = [(x.split(b':', 1)[0].lower(), x.split(b':', 1)[1].strip()) for x in head.split(b'\r\n')[1:]]
            n = [v for k, v in h if k == b'content-length']; te = [v for k, v in h if k == b'transfer-encoding']
            if te:
                b = rest.split(b'0\r\n\r\n', 1)[1] if b'0\r\n\r\n' in rest else b''; out.append((method, target, b'<chunked>')); continue
            n = int(n[0]) if n else 0
            out.append((method, target, rest[:n])); b = rest[n:]
    return out

def run_case(name, raw, proxy):
    n, marks = len(seen), [len(l.sent) for l in links]
    got = []
    try:
        with client(PROXIES[proxy]) as s:
            s.settimeout(.6); s.sendall(raw); rest = b''
            method = raw.split(b' ', 1)[0].decode('latin1')
            while True: st, body, rest = reply(s, method, rest); got.append((st, body)); method = 'GET'
    except EOFError: pass
    except OSError as e: got += [type(e).__name__] if not isinstance(e, TimeoutError) else []
    except ValueError as e: bad.append(f'{proxy}: {name}: {e}')
    time.sleep(.02)
    app = [x for x in seen[n:]]; marks += [0] * (len(links) - len(marks)); sent = upstream(links, marks)
    # What the app read is what the proxy sent, once and whole; the rest it refused. Order holds only within a connection.
    rest = [(m.decode(), t.decode('utf8', 'replace').replace('?', ' ', 1), b.decode('utf8', 'replace')) for m, t, b in sent]
    for a in app:
        as_sent = (a[0], a[1] + ' ' * bool(a[2]) + a[2], a[5])
        if as_sent in rest: rest.remove(as_sent)
        else: bad.append(f'{proxy}: {name}: the app read {a}, the proxy sent {sent}')
    print(f'{proxy:10} {name:28} client {" ".join(str(g[0]) if isinstance(g, tuple) else g for g in got) or "-":14} proxy sent {len(sent)}, app read {len(app)}' + (f'  {json.dumps(app[0], ensure_ascii=False)[:60]}' if app else ''))
    canaries(name, proxy)

def leaving(proxy):
    """What the app's side sees while a client waits, by what the client does."""
    ask = R('GET /wait HTTP/1.1')
    for name, act in {
        'stays': lambda s: None, 'closes': lambda s: s.close(), 'resets': lambda s: (s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b'\1\0\0\0\0\0\0\0'), s.close()),
        'half-closes': lambda s: s.shutdown(socket.SHUT_WR), 'pipelines another request': lambda s: s.sendall(G), 'pipelines and half-closes': lambda s: (s.sendall(G), s.shutdown(socket.SHUT_WR)),
    }.items():
        n = len(seen); marks = [len(l.sent) for l in links]
        s = client(PROXIES[proxy]); s.sendall(ask); time.sleep(.25); at = time.time(); act(s); time.sleep(.3)
        marks += [0] * (len(links) - len(marks))
        used = [l for l, m in zip(links, marks) if b'/wait' in l.sent[m:]][0]
        closed = f'closed {1000 * (used.closed - at):.0f} ms later' + (' by reset' if used.reset else '') if used.closed else 'kept open'
        early = sum(x[0] == b'GET' for x in upstream(links, marks)) - 1
        got = '-'
        try: got = str(reply(s)[0])
        except (OSError, EOFError, ValueError) as e: got = type(e).__name__
        time.sleep(.3); verdict = [x for x in seen[n:] if x in ('left', 'stayed')]
        print(f'{proxy:10} client {name:26} upstream {closed:26} further requests meanwhile {early}  while_connected: {" ".join(verdict)}  client got {got}')
        s.close(); canaries(f'a client that {name}', proxy)
        if name in ('stays', 'pipelines another request') and verdict[:1] != ['stayed']: bad.append(f'{proxy}: a client that {name} was taken for gone')
        if name in ('closes', 'resets') and verdict[:1] != ['left']: bad.append(f'{proxy}: a client that {name} was not noticed')

subprocess.run(['cargo', 'build', '-q', '-p', 'mote', '--example', 'probe'], cwd=ROOT, check=True)
app = subprocess.Popen([ROOT + '/target/debug/examples/probe', f'127.0.0.1:{APP}'], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
threading.Thread(target=app_lines, args=(app,), daemon=True).start(); threading.Thread(target=relay, daemon=True).start()
boxes = []
with tempfile.TemporaryDirectory() as d:
    os.chmod(d, 0o755); config(d)
    for name, image, cmd in [('caddy', 'caddy:2-alpine', ['caddy', 'run', '--config', '/c/Caddyfile', '--adapter', 'caddyfile']), ('nginx', 'nginx:1-alpine', ['nginx', '-c', '/c/nginx.conf', '-g', 'daemon off;']), ('haproxy', 'haproxy:lts-alpine', ['haproxy', '-f', '/c/haproxy.cfg'])]:
        box = f'mote-proxies-{os.getpid()}-{name}'; boxes.append(box)
        subprocess.run(['podman', 'run', '-d', '--rm', '--pull=never', '--name', box, '--network=host', '-v', d + ':/c:ro,z', 'docker.io/library/' + image, *cmd], check=True, capture_output=True)
    try:
        for name, cmd in [('caddy', ['caddy', 'version']), ('nginx', ['nginx', '-v']), ('haproxy', ['haproxy', '-v'])]:
            r = subprocess.run(['podman', 'exec', f'mote-proxies-{os.getpid()}-{name}', *cmd], capture_output=True, text=True); print((r.stdout + r.stderr).splitlines()[0])
        for p, port in PROXIES.items():
            for _ in range(100):
                try: client(port).close(); break
                except OSError: time.sleep(.05)
        only = sys.argv[1:]
        for proxy in PROXIES:
            canaries('start', proxy)
            for name, raw in CASES.items():
                if not only or name in only: run_case(name, raw, proxy)
            if not only or 'leaving' in only: leaving(proxy)
    finally:
        for b in boxes: subprocess.run(['podman', 'stop', '-t', '1', b], capture_output=True)
app.terminate()
print(f'{len(CASES)} cases and 6 ways to wait through {len(PROXIES)} proxies, {count} numbered requests')
for b in bad: print('WRONG', b)
sys.exit(bool(bad))
