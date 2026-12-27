"""Measure private dirty memory for 1,000 live clients of an otherwise idle notes process.

Build static notes with bench/build-static.sh, then run with MOTE_DB, MOTE_PORT and
ulimit -Sn 8192. Pass one or more binaries to compare. Uses a scratch database and
inserts three notes per binary to check that all clients receive each change.
"""
from contextlib import closing
import os, socket, subprocess, sys, time
from http.client import HTTPConnection
port = int(os.environ.get('MOTE_PORT', '9900'))
url = 'postgres://postgres:lab@127.0.0.1:55432/' + os.environ.get('MOTE_DB', 'lab')

def http(method, path, body=None):
    with closing(HTTPConnection('127.0.0.1', port, timeout=5)) as conn:
        conn.request(method, path, body)
        reply = conn.getresponse()
        reply.read()
        return reply.status

def until(sock, text):
    seen = b''
    while text not in seen:
        piece = sock.recv(4096)
        if not piece: raise EOFError(text)
        seen += piece

def sample(command):
    app = subprocess.Popen([command], env={'APP_DATABASE_URL': url, 'APP_LISTEN': f'127.0.0.1:{port}'}, stderr=subprocess.DEVNULL)
    viewers = []
    def dirty():
        return next(int(line.split()[1]) for line in open(f'/proc/{app.pid}/smaps_rollup') if line.startswith('Private_Dirty:'))
    try:
        for _ in range(100):
            try:
                if http('GET', '/healthz') == 200: break
            except OSError: pass
            if app.poll() is not None: raise RuntimeError(f'{command} exited with {app.returncode}')
            time.sleep(.025)
        else: raise RuntimeError(f'{command} did not start')
        time.sleep(11)
        idle = dirty()
        for _ in range(1000):
            s = socket.create_connection(('127.0.0.1', port), 5)
            viewers.append(s)
            s.sendall(b'GET /api/events HTTP/1.1\r\nhost:x\r\n\r\n')
        for s in viewers: until(s, b'ready')
        time.sleep(2.5)
        held = dirty()
        samples = []
        for _ in range(3):
            begin = time.monotonic()
            assert http('POST', '/api/notes', b'{"title":"live-measure","body":""}') == 201
            for s in viewers: until(s, b'changed')
            samples.append(round((time.monotonic()-begin)*1000,1))
        for s in viewers: s.close()
        viewers.clear()
        time.sleep(11)
        recovered = dirty()
        print(f'{command}: idle {idle} KB, held {held} KB, {(held-idle)/1000:.3f} KB per client, recovered {recovered} KB, publish to 1,000 clients ms {samples}', flush=True)
    finally:
        for s in viewers: s.close()
        if app.poll() is None:
            app.terminate()
            try: app.wait(6)
            except subprocess.TimeoutExpired: app.kill(); app.wait()

for command in sys.argv[1:] or [os.path.join(os.path.dirname(__file__), 'out/notes')]: sample(command)
