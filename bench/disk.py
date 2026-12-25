"""What does disk work do to other requests? One upload or download at a time against a disk slowed by the kernel (io.max of
a systemd scope), on the engine's own thread ("direct") and on mote-files' threads ("files"), while /healthz is timed.

disk.py [megabytes per second] [megabytes]. Needs a systemd user session with the io controller."""
import os, random, socket, subprocess, sys, tempfile, threading, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RATE, SIZE = int(sys.argv[1]) if len(sys.argv) > 1 else 20, (int(sys.argv[2]) if len(sys.argv) > 2 else 60) << 20
PORT = int(os.environ.get('MOTE_PORT', '9960')); UNIT = f'mote-disk-{os.getpid()}'
WHERE = os.environ.get('MOTE_DISK', os.path.expanduser('~/.cache'))
subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'mote-files', '--example', 'files'], cwd=ROOT, check=True)
def ask(raw, body=None):
    s = socket.create_connection(('127.0.0.1', PORT)); s.settimeout(120); s.sendall(raw)
    if body: s.sendall(body)
    n, b, h = 0, b'', None
    while d := s.recv(1 << 20):
        n += len(d)
        if h is None:
            b += d
            if b'\r\n\r\n' in b: h = b.split(b'\r\n\r\n')[0]
    s.close(); return int(h[9:12]) if h else 0, n
def health(stop, out):
    while not stop.is_set():
        t = time.perf_counter(); st, _ = ask(b'GET /healthz HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n'); out.append((time.perf_counter() - t) * 1000)
        assert st == 200; time.sleep(.002)
def timed(name, f):
    stop, out = threading.Event(), []; h = threading.Thread(target=health, args=(stop, out)); h.start()
    t = time.perf_counter(); r = f(); took = time.perf_counter() - t; stop.set(); h.join(); out.sort()
    print(f'{name:34} {r} {took:6.1f}s  healthz n={len(out):5} p50={out[len(out)//2]:7.2f}ms p99={out[len(out)*99//100]:8.2f}ms max={out[-1]:8.2f}ms', flush=True)
with tempfile.TemporaryDirectory(dir=WHERE) as d:
    body = random.randbytes(SIZE); drop = lambda n: (os.sync(), subprocess.run(['python3', '-c', 'import os,sys; f=os.open(sys.argv[1],0); os.posix_fadvise(f,0,0,os.POSIX_FADV_DONTNEED)', f'{d}/{n}'], check=True))
    limit = [x for k in ('IOWriteBandwidthMax', 'IOReadBandwidthMax') for x in ('-p', f'{k}={d} {RATE}M')] if RATE else []
    subprocess.run(['systemd-run', '--user', '--quiet', '--collect', '--unit', UNIT, *limit, ROOT + '/target/release/examples/files', f'127.0.0.1:{PORT}', d], check=True)
    try:
        for _ in range(200):
            try: socket.create_connection(('127.0.0.1', PORT)).close(); break
            except OSError: time.sleep(.01)
        print(f'disk limited to {RATE or "no"} MB/s, files of {SIZE >> 20} MB'); timed('nothing else', lambda: time.sleep(2))
        for way in ('direct', 'files'):
            put = lambda n: ask(f'PUT /{way}/{n} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {SIZE}\r\n\r\n'.encode(), body)[0]
            get = lambda n: ask(f'GET /{way}/{n} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n'.encode())[1] >= SIZE
            timed(f'{way}: write and fsync', lambda: put('a')); drop('a')
            timed(f'{way}: read, not cached', lambda: get('a')); timed(f'{way}: read, cached', lambda: get('a'))
            def many(f, n=8):
                r = []; ts = [threading.Thread(target=lambda i=i: r.append(f(f'm{i}'))) for i in range(n)]; [t.start() for t in ts]; [t.join() for t in ts]; return r[0] if len(set(r)) == 1 else r
            timed(f'{way}: 8 writes at once', lambda: many(put))
    finally: subprocess.run(['systemctl', '--user', 'stop', UNIT])
