"""Large files through a real Caddy and a real nginx, buffering and not, with HTTP/1.1, HTTP/2 and HTTP/3 in front.

big.py [gigabytes [site ...]]. Hashes are compared, connections are killed at random points, downloads are resumed, and /healthz, memory and
descriptors of the app are watched. Needs podman, a curl with HTTP/3, and three times the size free. Everything is deleted."""
import hashlib, os, random, shutil, signal, socket, subprocess, sys, tempfile, threading, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SIZE = int(float(sys.argv[1] if len(sys.argv) > 1 else 5) * (1 << 30)); BASE = int(os.environ.get('MOTE_PORT', '9960')) + 40; APP = BASE
SITES = {'caddy': BASE + 1, 'caddy buffering': BASE + 2, 'nginx': BASE + 3, 'nginx buffering': BASE + 4}
HTTP = {'1.1': ['--http1.1'], '2': ['--http2'], '3': ['--http3-only']}
BIN = os.environ.get('MOTE_FILES_BIN', ROOT + '/target/release/examples/files')
bad = []
def check(name, ok, info=''):
    print(('PASS ' if ok else 'FAIL ') + name, info, flush=True)
    if not ok: bad.append(name)

def config(d):
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-days', '2', '-subj', '/CN=localhost', '-addext', 'subjectAltName=DNS:localhost', '-keyout', d + '/key.pem', '-out', d + '/cert.pem'], check=True, capture_output=True); os.chmod(d + '/key.pem', 0o644)
    site = lambda name, more: 'https://localhost:%d {\n bind 127.0.0.1\n tls /c/cert.pem /c/key.pem\n reverse_proxy 127.0.0.1:%d {\n %s\n }\n}\n' % (SITES[name], APP, more)
    open(d + '/Caddyfile', 'w').write('{\n admin off\n auto_https off\n persist_config off\n}\n' + site('caddy', '') + site('caddy buffering', 'request_buffers 8MiB\n response_buffers 8MiB'))
    server = lambda name, on: 'server { listen 127.0.0.1:%d ssl; listen 127.0.0.1:%d quic; http2 on; ssl_certificate /c/cert.pem; ssl_certificate_key /c/key.pem; client_max_body_size 0; location / { proxy_pass http://app; proxy_http_version 1.1; proxy_set_header Connection ""; proxy_request_buffering %s; proxy_buffering %s; } }' % (SITES[name], SITES[name], on, on)
    open(d + '/nginx.conf', 'w').write('worker_processes 1; pid /tmp/n.pid; error_log stderr error; events {} http { access_log off; client_body_temp_path /t/b; proxy_temp_path /t/p; upstream app { server 127.0.0.1:%d; keepalive 4; } %s %s }' % (APP, server('nginx', 'off'), server('nginx buffering', 'on')))

def url(site, path): return f'https://localhost:{SITES[site]}{path}'
def curl(site, http, path, *more, **kw): return subprocess.run(['curl', '-sk', *HTTP[http], *more, url(site, path)], capture_output=True, **kw)
class Watch(threading.Thread):
    """Times /healthz straight at the app and notes the most memory it had."""
    def __init__(self): super().__init__(daemon=True); self.ms, self.anon, self.sock, self.bad, self.done = [], 0, 0, 0, False; self.start()
    def run(self):
        while not self.done:
            t = time.perf_counter()
            try:
                with socket.create_connection(('127.0.0.1', APP), 5) as s: s.sendall(b'GET /healthz HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n'); self.bad += b' 200 ' not in s.recv(999)
            except OSError: self.bad += 1
            self.ms.append((time.perf_counter() - t) * 1000); m = memory(); self.anon = max(self.anon, m['anon']); self.sock = max(self.sock, m['sock'])
            if m['sock'] > 8 << 20: print('  much socket memory:', m['sock'] >> 10, 'KB;', ' '.join(x for l in subprocess.run(['ss', '-tmnH', f'sport = :{APP}'], capture_output=True, text=True).stdout.splitlines() for x in l.split() if 'skmem' in x), flush=True)
            time.sleep(.02)
    def stop(self): self.done = True; self.join(); self.ms.sort(); return self
    def __str__(self): return f'healthz p50={self.ms[len(self.ms)//2]:.2f} p99={self.ms[len(self.ms)*99//100]:.2f} max={self.ms[-1]:.1f} ms{f", {self.bad} FAILED" if self.bad else ""}; app at most {self.anon >> 10} KB anonymous, {self.sock >> 10} KB socket memory'
def memory(): return {k: int(v) for k, v in (l.split() for l in open(CG + '/memory.stat'))}
def fds(): return len(os.listdir(f'/proc/{app.pid}/fd'))
def settle(n, secs=10):
    end = time.time() + secs
    while time.time() < end and fds() > n: time.sleep(.05)
    return fds()

subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-files', '--example', 'files'], cwd=ROOT, check=True, stderr=subprocess.DEVNULL)
work = tempfile.mkdtemp(prefix='mote-big-', dir=os.environ.get('MOTE_DISK', os.path.expanduser('~/.cache'))); os.chmod(work, 0o755)
if shutil.disk_usage(work).free < 4 * SIZE + (20 << 30): sys.exit('not enough free disk space')
boxes = []; unit = f'mote-big-{os.getpid()}'
try:
    for x in ('c', 'files', 't'): os.mkdir(f'{work}/{x}')
    os.chmod(work + '/t', 0o777); config(work + '/c')
    # Mostly holes, with random bytes at every megabyte, so that no piece may be missing, doubled or out of order.
    rnd = random.Random(7); src = work + '/source'; h = hashlib.sha256()
    with open(src, 'wb') as f:
        f.truncate(SIZE)
        for at in range(0, SIZE, 1 << 20): f.seek(at + rnd.randrange(4000)); f.write(rnd.randbytes(97))
    with open(src, 'rb') as f: want = hashlib.file_digest(f, 'sha256').hexdigest()
    env = {**os.environ, 'FILES_PACE_MS': '20000'}
    app = subprocess.Popen(['systemd-run', '--user', '--quiet', '--scope', '--collect', '--unit', unit, BIN, f'127.0.0.1:{APP}', work + '/files'], env=env, stderr=subprocess.DEVNULL)
    for name, image, cmd in [('caddy', 'caddy:2-alpine', ['caddy', 'run', '--config', '/c/Caddyfile', '--adapter', 'caddyfile']), ('nginx', 'nginx:1-alpine', ['nginx', '-c', '/c/nginx.conf', '-g', 'daemon off;'])]:
        boxes.append(f'{unit}-{name}'); subprocess.run(['podman', 'run', '-d', '--rm', '--pull=never', '--name', boxes[-1], '--network=host', '-v', work + '/c:/c:ro,z', '-v', work + '/t:/t:z', 'docker.io/library/' + image, *cmd], check=True, capture_output=True)
    for site in SITES:
        for _ in range(100):
            if curl(site, '1.1', '/healthz').stdout == b'ok': break
            time.sleep(.1)
    CG = '/sys/fs/cgroup' + open(f'/proc/{app.pid}/cgroup').read().strip().split('::')[1]
    for site in SITES: curl(site, '1.1', '/healthz')
    start = fds()
    for site in sys.argv[2:] or SITES:
        for http in HTTP:
            w = Watch(); t = time.time(); r = curl(site, http, '/files/big', '-T', src, '-H', 'Expect:', '-w', ' %{http_code} %{http_version}').stdout.decode(); up = time.time() - t; w.stop()
            check(f'{site}, HTTP/{http}: upload', r == f'{SIZE} {want} 200 {http}' and not w.bad, f'{up:.1f}s ({SIZE / up / 1e6:.0f} MB/s); {w}' if want in r else r)
            w = Watch(); t = time.time(); p = subprocess.Popen(['curl', '-sk', *HTTP[http], url(site, '/files/big')], stdout=subprocess.PIPE); back = hashlib.file_digest(p.stdout, 'sha256').hexdigest(); p.wait(); down = time.time() - t; w.stop()
            check(f'{site}, HTTP/{http}: download', back == want and p.returncode == 0 and not w.bad, f'{down:.1f}s ({SIZE / down / 1e6:.0f} MB/s); {w}')
            # Early answers, while the rest is still being sent.
            r = curl(site, http, '/early', '-T', src, '-H', 'Expect:', '-w', '%{http_code}', timeout=60).stdout; check(f'{site}, HTTP/{http}: an early 403 arrives', r == b'403', r)
            # Unknown length, as a browser streaming a request sends it.
            with open(src, 'rb') as f: r = subprocess.run('head -c 300000000 | curl -sk %s -T - -X PUT %s' % (HTTP[http][0], url(site, '/files/part')), shell=True, stdin=f, capture_output=True).stdout.decode()
            with open(src, 'rb') as f: part = hashlib.sha256(f.read(300_000_000)).hexdigest()
            check(f'{site}, HTTP/{http}: upload of unknown length', r == f'300000000 {part}', r)
            # Cut both ways at random points, then the download is resumed until it is whole.
            for _ in range(6):
                p = subprocess.Popen(['curl', '-sk', *HTTP[http], '-T', src, '-H', 'Expect:', url(site, '/files/cut')], stdout=subprocess.DEVNULL); time.sleep(rnd.uniform(.05, 1.2)); p.send_signal(signal.SIGKILL); p.wait()
            out = work + '/back'; tries = 0
            while tries < 200:
                tries += 1; p = subprocess.Popen(['curl', '-sk', *HTTP[http], '-C', '-', '-o', out, url(site, '/files/part')])
                try:
                    if p.wait(rnd.uniform(.03, .15) * (1 + tries / 5)) == 0: break  # Longer each time: nginx goes on serving killed HTTP/3 clients for a minute.
                except subprocess.TimeoutExpired: p.send_signal(signal.SIGKILL); p.wait()
            with open(out, 'rb') as f: same = hashlib.file_digest(f, 'sha256').hexdigest() == part
            os.remove(out); names = sorted(os.listdir(work + '/files')); t = time.time(); left = settle(start, 150); waited = time.time() - t
            check(f'{site}, HTTP/{http}: killed uploads leave nothing, a killed download resumes', same and names == ['big', 'part'] and left <= start, f'{tries} tries, {names}, {left} descriptors after {waited:.0f}s')  # Over HTTP/3 a killed client says nothing, so the proxy or the app has to run out of patience.
            [os.remove(f'{work}/files/{n}') for n in names]
    [subprocess.run(['podman', 'stop', '-t', '1', b], capture_output=True) for b in boxes]; boxes = []
    left = settle(8); time.sleep(8); m = memory(); check('descriptors and memory afterwards', left <= 8 and m['anon'] < 600 << 10, f'{left} descriptors, {m["anon"] >> 10} KB anonymous, {m["sock"] >> 10} KB socket memory')
finally:
    for b in boxes: subprocess.run(['podman', 'stop', '-t', '1', b], capture_output=True)
    subprocess.run(['systemctl', '--user', 'stop', unit + '.scope'], capture_output=True)
    subprocess.run(['podman', 'unshare', 'rm', '-rf', work + '/t'], capture_output=True); shutil.rmtree(work, ignore_errors=True)
sys.exit(bool(bad))
