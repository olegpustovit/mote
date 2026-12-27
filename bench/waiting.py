"""What do small downloads cost that wait for a slow disk? Each client asks for a file of its own of 30 KB that is not cached, from a
disk slowed by the kernel (io.max of a systemd scope), and private memory is read ten times a second.
waiting.py BINARY [CLIENTS] [MEGABYTES PER SECOND]. Needs a systemd user session with the io controller."""
import os, re, resource, selectors, socket, subprocess, sys, tempfile, threading, time
binary, n, rate = os.path.abspath(sys.argv[1]), *(int(sys.argv[i]) if len(sys.argv) > i else d for i, d in ((2, 1000), (3, 3)))
P = int(os.environ.get('MOTE_PORT', '9965')); SIZE = 30_000; soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE); resource.setrlimit(resource.RLIMIT_NOFILE, (min(hard, 12288), hard))
def conn(): s = socket.create_connection(('127.0.0.1', P)); s.settimeout(120); return s
def get(path): return f'GET {path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode()
def memory():
    """Private dirty KB, of that anonymous, and all that is mapped."""
    t = open(f'/proc/{pid}/smaps_rollup').read(); v = int(re.search(r'VmSize:\s+(\d+)', open(f'/proc/{pid}/status').read())[1])
    return int(re.search(r'Private_Dirty:\s+(\d+)', t)[1]), v
def show(what, more=''): print(f'{what:42} {"%d KB private, %d KB mapped" % memory()}{more}', flush=True)

with tempfile.TemporaryDirectory(prefix='mote-waiting-', dir=os.environ.get('MOTE_DISK', os.path.expanduser('~/.cache'))) as d:
    want = os.urandom(SIZE - 8)
    for i in range(n):
        with open(f'{d}/{i}', 'wb') as f: f.write(b'%8d' % i + want); f.flush(); os.fsync(f.fileno())
    def drop():
        for i in range(n): f = os.open(f'{d}/{i}', os.O_RDONLY); os.posix_fadvise(f, 0, 0, os.POSIX_FADV_DONTNEED); os.close(f)
    app = subprocess.Popen(['systemd-run', '--user', '--quiet', '--scope', '--collect', '-p', f'IOReadBandwidthMax={d} {rate}M', binary, f'127.0.0.1:{P}', d], stderr=subprocess.DEVNULL); pid = app.pid
    try:
        for _ in range(500):
            try: conn().close(); break
            except OSError: time.sleep(.01)
        time.sleep(12); print(f'{os.path.basename(binary)}: {n} clients, {SIZE} bytes each, {rate} MB/s'); show('fresh')
        for wave in 1, 2, 3:
            drop(); cs = [conn() for _ in range(n)]; time.sleep(1); show(f'{wave}: all connected, nothing asked')
            peak = [0, 0]; ms = []; done = threading.Event()
            def watch():
                while not done.is_set(): peak[:] = map(max, peak, memory()); time.sleep(.1)
            def health():
                with conn() as s:
                    while not done.is_set(): t = time.perf_counter(); s.sendall(get('/healthz')); s.recv(999); ms.append((time.perf_counter() - t) * 1000); time.sleep(.005)
            ts = [threading.Thread(target=f) for f in (watch, health)]; [t.start() for t in ts]
            t = time.time(); sel = selectors.DefaultSelector(); got = {}
            for i, s in enumerate(cs): s.sendall(get(f'/files/{i}')); s.setblocking(False); sel.register(s, selectors.EVENT_READ, i); got[i] = b''
            right = 0; statuses = {}; first = None
            while got:
                for k, _ in sel.select(60):
                    i = k.data; b = k.fileobj.recv(1 << 17); got[i] += b; first = first or time.time() - t
                    head, _, body = got[i].partition(b'\r\n\r\n'); st = head[9:12]
                    if not b or len(body) >= SIZE or st not in (b'200', b''): right += body == b'%8d' % i + want; statuses[st.decode()] = statuses.get(st.decode(), 0) + 1; sel.unregister(k.fileobj); del got[i]
            took = time.time() - t; done.set(); [x.join() for x in ts]; ms.sort()
            print(f'{wave}: waiting, at most'.ljust(42), f'{peak[0]} KB private, {peak[1]} KB mapped; {took:.1f} s, {right} right, statuses {statuses}; healthz p50 {ms[len(ms) // 2]:.2f} max {ms[-1]:.1f} ms', flush=True)
            [s.close() for s in cs]; time.sleep(20); show(f'{wave}: 20 s after the last left')
    finally: app.terminate(); app.wait()
