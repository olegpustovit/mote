"""What a rare route with large state costs an app that is idle afterwards. Usage:
  cargo build --release -p mote --example large
  flock -o ~/.cache/mote-bench.lock python3 bench/large.py target/release/examples/large [more builds]
Every line is a new process: some traffic, then private memory after a quiet spell, in KB, by where it is.
A build with --features count also says what 1,000 small reads allocate."""
import os, re, socket, subprocess, sys, time
KB = (0, 1, 4, 16, 64)

def conn(port):
    s = socket.create_connection(('127.0.0.1', port)); s.settimeout(5); return s
def send(s, path): s.sendall(f'GET /{path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode())
def read(s):
    b = b''
    while b'\r\n\r\n' not in b or len(b) < b.index(b'\r\n\r\n') + 4 + int(re.search(rb'content-length: (\d+)', b)[1]):
        d = s.recv(65536)
        if not d: raise OSError('closed')
        b += d
    if not b.startswith(b'HTTP/1.1 200'): raise OSError(b[:40])
    return b.split(b'\r\n\r\n', 1)[1]
def ask(s, path): send(s, path); return read(s)
def together(port, path, n):
    held = [conn(port) for _ in range(n)]
    for s in held: send(s, path)
    for s in held: read(s)
    return held
def close(held):
    for s in held: s.close()

# Each returns the connections that stay open while the app is idle.
def small(port):
    s = conn(port); [ask(s, '') for _ in range(50)]; return [s]
def small_closed(port): close(small(port)); return []
def rare_closed(port): close(small(port)); close(together(port, 'rare', 8)); return []
def rare_held(port): held = small(port); close(together(port, 'rare', 1)); return held
def rare8_held(port): held = small(port); close(together(port, 'rare', 8)); return held
def slow8_held(port): held = small(port); close(together(port, 'slow', 8)); return held
CASES = [('small reads, closed', small_closed), ('small reads, 1 held', small), ('8 slow small, 1 held', slow8_held),
         ('1 rare, 1 held', rare_held), ('8 rare, 1 held', rare8_held), ('8 rare, closed', rare_closed)]

def memory(pid):
    """Private dirty KB: heap and other anonymous memory, stack, the binary's own pages."""
    heap = stack = image = 0
    for block in re.split(r'(?m)(?=^[0-9a-f]+-[0-9a-f]+ )', open(f'/proc/{pid}/smaps').read()):
        if not block: continue
        name = block.splitlines()[0].split()[5:]
        kb = int(re.search(r'Private_Dirty:\s+(\d+)', block)[1])
        if name == ['[stack]']: stack += kb
        elif not name or name == ['[heap]'] or name[0].startswith('[anon'): heap += kb
        else: image += kb
    return heap, stack, image

def free_port():
    with socket.socket() as s: s.bind(('127.0.0.1', 0)); return s.getsockname()[1]
def start(binary, kb, *how):
    port = free_port(); app = subprocess.Popen([binary, f'127.0.0.1:{port}', str(kb), *how], env={}, stderr=subprocess.DEVNULL)
    for _ in range(200):
        try: conn(port).close(); return app, port
        except OSError: time.sleep(.01)
    sys.exit(f'{binary} does not listen')

if __name__ == '__main__':
    os.system('uptime; git rev-parse --short HEAD; git status --short | head -5')
    for binary in sys.argv[1:]:
        print(f'== {binary} ({os.path.getsize(binary)} bytes)')
        with open(binary, 'rb+') as f: os.fsync(f)  # Pages of a new file count as dirty until they are written.
        runs = [(kb, how, name, case, *start(binary, kb, *how)) for kb in KB for how in ((), ('boxed',)) if kb or not how for name, case in CASES]
        try:
            held = [run[3](run[5]) for run in runs]; time.sleep(4)
            for kb, how, name, _, app, _ in runs:
                if (kb, how, name) and name == CASES[0][0]: print(f'{kb} KB {"boxed" if how else ""}')
                h, s, i = memory(app.pid); print(f'  {name:<22} {h + s + i:>5} = heap {h:>4}  stack {s:>3}  image {i:>3}')
            for kb, how, name, _, _, port in runs:
                if name != CASES[0][0]: continue
                s = conn(port)
                try: ask(s, 'allocs')
                except (OSError, TypeError): break
                try: a, b = int(ask(s, 'allocs')), int(ask(s, 'allocs'))
                except ValueError: break
                for _ in range(1000): ask(s, '')
                print(f'{kb} KB {"boxed" if how else "":<6} allocations in 1,000 small reads: {int(ask(s, "allocs")) - b - (b - a)}')
        finally:
            for run in runs: run[4].kill(); run[4].wait()
