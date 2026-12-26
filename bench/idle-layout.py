# Trace a static notes binary and count its populated x86-64 page-table regions.
# Usage: flock -o ~/.cache/mote-bench.lock python3 bench/idle-layout.py bench/out/notes
# MOTE_IDLE_SECONDS=60 samples after a full minute without requests.
import os, re, signal, struct, subprocess, sys, time, urllib.request
from pathlib import Path

port = os.environ.get('MOTE_PORT', '9910')
db = os.environ.get('MOTE_DB', 'lab')
quiet = int(os.environ.get('MOTE_IDLE_SECONDS', '10'))
out = Path('target/idle-layout.strace')
out.parent.mkdir(exist_ok=True)
env = dict(APP_LISTEN=f'127.0.0.1:{port}',
           APP_DATABASE_URL=f'postgres://postgres:lab@127.0.0.1:55432/{db}')
tracer = subprocess.Popen(['strace', '-q', '-e', 'brk,mmap,mremap,mprotect,munmap,madvise,sigaltstack,epoll_ctl', '-o', str(out), sys.argv[1]], env=env, stderr=subprocess.DEVNULL)

def get(path):
    with urllib.request.urlopen(f'http://127.0.0.1:{port}/{path}', timeout=2) as response:
        return response.read()

def listening(pid):
    addr = f"0100007F:{int(port):04X}"
    with open(f"/proc/{pid}/net/tcp") as table:
        next(table)
        sockets = {fields[9] for fields in map(str.split, table) if fields[1:4:2] == [addr, "0A"]}
    # The TCP table covers the network namespace. A listener counts only if this app owns it.
    for fd in Path(f"/proc/{pid}/fd").iterdir():
        try:
            target = os.readlink(fd)
        except FileNotFoundError:
            continue
        if target.startswith("socket:[") and target[8:-1] in sockets:
            return True
    return False

def sample(pid, label):
    print(label)
    proc = Path(f'/proc/{pid}')
    for key in ('VmPTE', 'VmStk'):
        print(next(line for line in (proc/'status').read_text().splitlines() if line.startswith(key)))
    page = os.sysconf('SC_PAGE_SIZE')
    ranges = [set(), set(), set()]
    with (proc/'pagemap').open('rb', buffering=0) as pm:
        for block in re.split(r'(?m)(?=^[0-9a-f]+-[0-9a-f]+ )', (proc/'smaps').read_text()):
            if not block: continue
            lines = block.splitlines(); name = lines[0].split()
            if '[vsyscall]' in name: continue
            start, end = [int(x, 16) for x in name[0].split('-')]
            fields = ('Rss:', 'Anonymous:', 'Private_Dirty:')
            memory = [line for line in lines if line.startswith(fields)]
            entries = os.pread(pm.fileno(), (end-start)//page*8, start//page*8)
            present = 0
            for i, (entry,) in enumerate(struct.iter_unpack('Q', entries)):
                if entry >> 63:
                    present += 1
                    for shift, regions in zip((21, 30, 39), ranges):
                        regions.add((start+i*page) >> shift)
            print(' '.join(name[:2]), Path(name[-1]).name if len(name) > 5 else '', *memory, f'present={present}')
    print('populated regions (2 MiB, 1 GiB, 512 GiB)', *map(len, ranges))

pid = None
try:
    for _ in range(100):
        children = Path(f'/proc/{tracer.pid}/task/{tracer.pid}/children').read_text().split()
        if children: pid = int(children[0]); break
        if tracer.poll() is not None: raise RuntimeError('strace exited before startup')
        time.sleep(.02)
    if pid is None: raise RuntimeError('traced app did not start')
    for _ in range(100):
        if listening(pid): break
        time.sleep(.03)
    else:
        raise RuntimeError('app did not listen')
    sample(pid, 'ready before HTTP traffic')
    get('api/notes'); get('assets/app-1a2b3c4d.js')
    sample(pid, 'immediately after traffic')
    time.sleep(quiet)
    sample(pid, f'idle after {quiet} s without traffic')
finally:
    if pid is not None:
        try: os.kill(pid, signal.SIGTERM)
        except ProcessLookupError: pass
    if tracer.wait(7): raise RuntimeError('traced app did not exit cleanly')
print(out.read_text())
