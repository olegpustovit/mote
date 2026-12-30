"""What a long turn costs an opted-in app on one loop in the three seconds after it, while the engine measures its waits.

closer.py build REF...   builds the server and the load generator (release)
closer.py run REF...     three alternating rounds, about 2.5 s for each line

A REF is a commit or tag. Each runs without a long turn before the load, and with one ("after a stall") unless it is the
first REF, the baseline: an engine from before the measuring would start a second loop.
SERVER_CPU and LOAD_CPU are the CPUs to use, 4 and 6 unless set. PORT is 9741 unless set.
"""
import glob, os, re, socket, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = ROOT + '/target/closer'
PORT = int(os.environ.get('PORT', 9741))

def sha(ref): return subprocess.check_output(['git', 'rev-parse', '--short', ref + '^{commit}'], cwd=ROOT, text=True).strip()

def build(ref):
    work = f'{OUT}/{sha(ref)}'
    os.makedirs(work + '/engine', exist_ok=True)
    tree = subprocess.run(['git', 'archive', ref], cwd=ROOT, stdout=subprocess.PIPE, check=True).stdout
    subprocess.run(['tar', '-x', '-C', work + '/engine'], input=tree, check=True)
    with open(work + '/Cargo.toml', 'w') as f:
        f.write('[package]\nname="closer"\nversion="0.0.0"\nedition="2024"\n[workspace]\nexclude=["engine"]\n'
            '[dependencies]\nmote={path="engine/crates/mote"}\n[[bin]]\nname="closer"\npath="closer.rs"\n'
            '[profile.release]\nopt-level="s"\ncodegen-units=1\nlto="fat"\nstrip="symbols"\n')
    with open(ROOT + '/bench/closer.rs') as a, open(work + '/closer.rs', 'w') as b: b.write(a.read())
    subprocess.run(['cargo', 'build', '-q', '--release', '--target-dir', work + '/target'], cwd=work, check=True)

def ask(s, path):
    s.sendall(f'GET {path} HTTP/1.1\r\nhost: x\r\n\r\n'.encode())
    b = b''
    while b'\r\n\r\n' not in b or not b.split(b'\r\n\r\n', 1)[1]:
        got = s.recv(4096)
        assert got, 'closed'
        b += got
    return b.split(b'\r\n\r\n', 1)[1].decode()

def cpu(pid): return sum(int(open(p).read().split()[0]) for p in glob.glob(f'/proc/{pid}/task/*/schedstat'))

def one(ref, stall):
    server = subprocess.Popen(['taskset', '-c', os.environ.get('SERVER_CPU', '4'), f'{OUT}/{sha(ref)}/target/release/closer', f'127.0.0.1:{PORT}'],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(200):
            try: first = socket.create_connection(('127.0.0.1', PORT)); break
            except OSError: time.sleep(.01)
        # A stall counts only while a second connection is open. The load then runs on one, so that it starts no loop.
        with first, socket.create_connection(('127.0.0.1', PORT)) as second:
            ask(first, '/'); ask(second, '/')
            if stall: ask(first, '/stall')
        time.sleep(.05)
        before = cpu(server.pid)
        # perf counts the server for as long as the load runs.
        load = subprocess.run(['perf', 'stat', '-x,', '-e', 'instructions:u,instructions:k', '-p', str(server.pid), '--', 'taskset', '-c', os.environ.get('LOAD_CPU', '6'), ROOT + '/target/release/load', f'127.0.0.1:{PORT}', '/', '1', '2'], capture_output=True, text=True, check=True)
        used = cpu(server.pid) - before
        with socket.create_connection(('127.0.0.1', PORT)) as s: loops = ask(s, '/')
        rps = int(re.search(r'rps=(\d+)', load.stdout)[1])
        # On a computer with two kinds of cores, one kind reports that it counted nothing.
        counts = [l.split(',')[0] for l in load.stderr.splitlines() if 'instructions' in l]
        instructions = sum(int(n) for n in counts if n.isdigit())
        print(f'{ref} {sha(ref)} {"after a stall" if stall else "no stall"}: {rps} requests/s, {used / (2 * rps):.0f} ns CPU/request, {instructions / (2 * rps):.0f} instructions/request, loops {loops}', flush=True)
    finally:
        server.terminate(); server.wait()

how, *refs = sys.argv[1:]
if how == 'build':
    for ref in refs: build(ref)
    subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'load'], cwd=ROOT, check=True)
elif how == 'run':
    cases = [(refs[0], False)] + [(ref, stall) for ref in refs[1:] for stall in (False, True)]
    for round in range(3):
        for case in cases if round % 2 == 0 else cases[::-1]: one(*case)
else: sys.exit(__doc__)
