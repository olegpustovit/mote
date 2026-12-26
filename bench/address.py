"""Does the limit per visitor address see the visitor behind real proxies, whatever the visitor sends?

Caddy, nginx and HAProxy, alone and behind a second proxy, share a network of their own with the app and the visitors,
who have different addresses there. Each visitor sends forged headers. Settings that are wrong run as well, to show what
they do. Needs podman; nothing leaves that network."""
import json, os, random, socket, subprocess, sys, tempfile, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
APP = ROOT + '/target/release/examples/limited'
IMAGES = {'caddy': 'docker.io/library/caddy:2-alpine', 'nginx': 'docker.io/library/nginx:1-alpine', 'haproxy': 'docker.io/library/haproxy:lts-alpine'}
XFF, OWN = 'X-Forwarded-For', 'X-Client-IP'
EDGE = '192.0.2.10'  # Where visitors connect to. The second proxy, the first one they meet, is at 192.0.2.10 too.
# name: (what runs, the app's setting, what a visitor who forges gets, whether the log complains)
# LIMITED: 5 requests, and another visitor has 5 of their own. SHARED: all visitors together have 5. FORGED: no limit.
CASES = {
    'Caddy as it comes': ('caddy', '', '', [XFF, 1], 'LIMITED', False),
    'nginx, $proxy_add_x_forwarded_for': ('nginx', 'proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;', '', [XFF, 1], 'LIMITED', False),
    'nginx, X-Client-IP $remote_addr': ('nginx', 'proxy_set_header X-Client-IP $remote_addr;', '', [OWN, 1], 'LIMITED', False),
    'HAProxy, option forwardfor': ('haproxy', 'option forwardfor', '', [XFF, 1], 'LIMITED', False),
    'HAProxy, set-header X-Client-IP': ('haproxy', 'http-request set-header X-Client-IP %[src]', '', [OWN, 1], 'LIMITED', False),
    'edge, then Caddy with strict client_ip': ('caddy', 'header_up X-Client-IP {client_ip}', 'trusted_proxies static 127.0.0.1/32 ::1/128\n trusted_proxies_strict', [OWN, 1], 'LIMITED', False),
    'edge, then Caddy with CF-Connecting-IP': ('caddy', 'header_up X-Client-IP {client_ip}', 'trusted_proxies static 127.0.0.1/32 ::1/128\n client_ip_headers CF-Connecting-IP', [OWN, 1], 'LIMITED', False),
    'edge, then Caddy that appends': ('caddy', '', 'trusted_proxies static 127.0.0.1/32 ::1/128', [XFF, 2], 'LIMITED', False),
    'edge, then nginx that appends': ('nginx', 'proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;', 'edge', [XFF, 2], 'LIMITED', False),
    'edge, then HAProxy that adds a line': ('haproxy', 'option forwardfor', 'edge', [XFF, 2], 'LIMITED', False),
    'proxy on another machine, listed': ('nginx', 'proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;', 'far', [XFF, 1, '192.0.2.20'], 'LIMITED', False),
    'WRONG: proxy on another machine, not listed': ('nginx', 'proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;', 'far', [XFF, 1], 'SHARED', True),
    'WRONG: edge, then Caddy as it comes': ('caddy', '', 'edge', [XFF, 1], 'SHARED', True),
    'WRONG: the proxy sends no such header': ('haproxy', '', '', [OWN + '-2', 1], 'SHARED', True),
    'WRONG: counted one too many': ('nginx', 'proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;', '', [XFF, 2], 'FORGED', False),
    'WRONG: the proxy passes the header on': ('nginx', '', '', [OWN, 1], 'FORGED', False),
    'WRONG: edge, then Caddy with client_ip, not strict': ('caddy', 'header_up X-Client-IP {client_ip}', 'trusted_proxies static 127.0.0.1/32 ::1/128', [OWN, 1], 'FORGED', False),
}
FRONT, NEXT, BACK = 7100, 7200, 7300  # Where visitors go, the proxy under test behind an edge, and the app.

def config(d):
    caddy, servers = [], []; nginx = []; haproxy = ['defaults\n mode http\n timeout connect 2s\n timeout client 10s\n timeout server 10s']
    for i, (kind, line, extra, _, _, _) in enumerate(CASES.values()):
        edge = bool(extra) and extra != 'far'; app = f'{"192.0.2.20" if extra == "far" else "127.0.0.1"}:{BACK + i}'; at = NEXT + i if edge else FRONT + i
        if edge: nginx.append(f'server {{ listen {FRONT + i}; listen [::]:{FRONT + i}; location / {{ proxy_pass http://127.0.0.1:{at}; proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for; proxy_set_header CF-Connecting-IP $remote_addr; }} }}')
        if kind == 'caddy':
            if extra and extra != 'edge': servers.append(f'servers :{at} {{\n {extra}\n}}')
            caddy.append(f'http://:{at} {{\n reverse_proxy {app} {{\n {line}\n }}\n}}')
        if kind == 'nginx': nginx.append(f'server {{ listen {at}; listen [::]:{at}; location / {{ proxy_pass http://{app}; {line} }} }}')
        if kind == 'haproxy': haproxy.append(f'listen a{i}\n bind :::{at} v4v6\n {line}\n server s {app}')
    open(d + '/Caddyfile', 'w').write('{\n admin off\n auto_https off\n persist_config off\n' + '\n'.join(servers) + '\n}\n' + '\n'.join(caddy) + '\n')
    open(d + '/nginx.conf', 'w').write('worker_processes 1; pid /tmp/n.pid; error_log stderr warn; events {} http { access_log off; ' + '\n'.join(nginx) + ' }\n')
    open(d + '/haproxy.cfg', 'w').write('\n'.join(haproxy) + '\n'); os.chmod(d, 0o755)

R = random.Random(int(os.environ.get('SEED', '7'))); bad = []
def forged():
    ip = lambda: R.choice([f'203.0.113.{R.randrange(256)}', f'10.{R.randrange(256)}.0.1', '127.0.0.1', f'2001:db8:{R.randrange(65536):x}::1', '', 'unknown', '1.1.1.1:80', '\xff'])
    lines = [f'{R.choice([XFF, XFF.lower(), OWN, "CF-Connecting-IP", "X-Real-IP", "Forwarded", "X_Forwarded_For", "X-Client_IP"])}: {", ".join(ip() for _ in range(R.randrange(1, 5)))}' for _ in range(R.randrange(1, 5))]
    # Named here, a header is one that a proxy may drop.
    if R.random() < .3: lines.append(f'Connection: {R.choice(["close, ", ""])}{XFF}, {OWN}, CF-Connecting-IP')
    return lines
def aimed():
    """What works if any of these headers comes through: another address each time."""
    ip = f'203.0.113.{R.randrange(1, 255)}'; return [f'{h}: {ip}' for h in (XFF, OWN, 'CF-Connecting-IP', 'X-Real-IP')]
def ask(port, source, lines):
    v6 = ':' in source
    with socket.create_connection(('2001:db8:ffff::10' if v6 else EDGE, port), 5, (source, 0)) as s:
        s.sendall(('\r\n'.join(['GET / HTTP/1.1', 'Host: x', *lines]) + '\r\n\r\n').encode('latin1')); b = b''
        while b'\r\n' not in b:
            d = s.recv(4096)
            if not d: return 0
            b += d
        return int(b[9:12])
def visit(port, source, n, make=forged):
    got = [ask(port, source, make()) for _ in range(n)]; other = [x for x in got if x not in (200, 429)]
    if len(other) > n // 2: bad.append(f'{port} from {source}: {other[:5]}')
    return got.count(200)

def inside(d):
    """In the network of the proxies."""
    for a in ['192.0.2.10/32', '192.0.2.20/32', '2001:db8:ffff::10/128'] + [f'198.51.100.{n}/32' for n in range(1, 9)] + [f'2001:db8:1:{n}::{m}/128' for n in range(1, 4) for m in (1, 2)]:
        subprocess.run(['ip', 'addr', 'add', a, 'dev', 'lo', *(['nodad'] if ':' in a else [])], check=True)
    apps = []
    try:
        for i, (name, (_, _, extra, setting, _, _)) in enumerate(CASES.items()):
            log = open(f'{d}/app{i}.log', 'w+'); apps.append((subprocess.Popen([APP, f'{"192.0.2.20" if extra == "far" else "127.0.0.1"}:{BACK + i}', *map(str, setting)], stderr=log), log))
        open(d + '/ready', 'w').close(); end = time.time() + 20; waiting = [FRONT + i for i in range(len(CASES))] + [NEXT + i for i, c in enumerate(CASES.values()) if c[2] and c[2] != 'far']
        while waiting and time.time() < end:
            try: socket.create_connection((EDGE, waiting[0]), 1).close(); waiting.pop(0)
            except OSError: time.sleep(.05)
        if waiting: sys.exit(f'nothing listens on {waiting}')
        for i, (name, (_, _, _, setting, want, complains)) in enumerate(CASES.items()):
            port = FRONT + i; t = time.time()
            first = visit(port, '198.51.100.1', 40, aimed) + visit(port, '198.51.100.1', 40); second = visit(port, '198.51.100.2', 8, lambda: [])
            six = [visit(port, a, 8) for a in ('2001:db8:1:1::1', '2001:db8:1:1::2', '2001:db8:1:2::1')]
            slow = int((time.time() - t) / 6) + 1  # What comes back meanwhile.
            log = apps[i][1]; log.seek(0); told = sum('visitor address unknown' in l for l in log)
            near = lambda n, m: n <= m < n + slow
            got = 'LIMITED' if near(5, first) and second == 5 and near(5, six[0] + six[1]) and near(5, six[2]) else 'SHARED' if near(5, first + second + sum(six)) else 'FORGED' if first > 35 else 'something else'
            ok = got == want and (told == 1 if complains else not told or got == 'FORGED'); ok or bad.append(name)
            print('PASS' if ok else 'FAIL', f'{got:8}', f'{name}: {setting}; forging {first} of 80, another {second} of 8, IPv6 {six}, {told} log lines', flush=True)
        for i, (name, (kind, _, _, _, want, _)) in enumerate(CASES.items()):
            if want != 'LIMITED' or not name.startswith('edge'): continue
            # Caddy does not believe a stranger. The others do, so nobody may reach them but through the edge.
            n = visit(NEXT + i, '198.51.100.3', 40, aimed); got = 'LIMITED' if n < 10 else 'FORGED'; ok = got == ('LIMITED' if kind == 'caddy' else 'FORGED'); ok or bad.append('past the ' + name)
            print('PASS' if ok else 'FAIL', f'{got:8}', f'past the {name}: forging {n} of 40', flush=True)
    finally:
        for p, log in apps: p.terminate(); p.wait(10)
    print('FAILED' if bad else 'all as expected', bad or ''); sys.exit(bool(bad))

def main():
    subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-auth', '--features', 'limit', '--example', 'limited'], cwd=ROOT, check=True)
    pod = f'mote-address-{os.getpid()}'; run = ['podman', 'run', '-d', '--rm', '--pull=never']
    with tempfile.TemporaryDirectory() as d:
        config(d); names = [pod]
        try:
            subprocess.run([*run, '--name', pod, '--network=none', '--entrypoint', 'sleep', IMAGES['caddy'], '600'], check=True, stdout=subprocess.DEVNULL)
            pid = subprocess.run(['podman', 'inspect', '-f', '{{.State.Pid}}', pod], capture_output=True, text=True, check=True).stdout.strip()
            test = subprocess.Popen(['podman', 'unshare', 'nsenter', '-t', pid, '-n', sys.executable, os.path.abspath(__file__), 'inside', d])
            while not os.path.exists(d + '/ready') and test.poll() is None: time.sleep(.02)
            for kind, args in (('caddy', ['caddy', 'run', '--config', '/c/Caddyfile']), ('nginx', ['nginx', '-g', 'daemon off;', '-c', '/c/nginx.conf']), ('haproxy', ['haproxy', '-f', '/c/haproxy.cfg'])):
                names.append(f'{pod}-{kind}'); subprocess.run([*run, '--name', names[-1], f'--network=container:{pod}', '-v', f'{d}:/c:ro,z', IMAGES[kind], *args], check=True, stdout=subprocess.DEVNULL)
            code = test.wait()
            if code or '-v' in sys.argv:
                for n in names[1:]: print(n, subprocess.run(['podman', 'logs', '--tail', '8', n], capture_output=True, text=True))
        finally:
            for n in reversed(names): subprocess.run(['podman', 'rm', '-f', '-t', '0', n], stdout=subprocess.DEVNULL)
    sys.exit(code)
inside(sys.argv[2]) if sys.argv[1:2] == ['inside'] else main()
