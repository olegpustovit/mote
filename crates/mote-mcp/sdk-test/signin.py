#!/usr/bin/env python3
# Sign-in against apps/notes end to end, with a provider inside this script. Not part of `cargo t`.
#
#   cargo build -p notes --features signin && MOTE_DB=lab MOTE_PORT=9900 python3 -I crates/mote-mcp/sdk-test/signin.py
#
# The provider takes MOTE_PORT + 1. NOTES_BIN names another binary built with the feature.
import base64, hashlib, http.client, json, os, signal, subprocess, sys, threading, time, urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..', '..'))
DB, PORT = os.environ.get('MOTE_DB', 'lab'), int(os.environ.get('MOTE_PORT', '9900'))
ISSUER, APP, ORIGIN = f'http://127.0.0.1:{PORT + 1}', f'127.0.0.1:{PORT}', f'http://127.0.0.1:{PORT}'
codes = {}
def b64(b): return base64.urlsafe_b64encode(b).rstrip(b'=').decode()
class P(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, status, body=b'', headers={}):
        self.send_response(status)
        for k, v in headers.items(): self.send_header(k, v)
        self.send_header('content-length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        u = urllib.parse.urlsplit(self.path); q = dict(urllib.parse.parse_qsl(u.query))
        if u.path == '/.well-known/openid-configuration':
            return self.send(200, json.dumps({'issuer': ISSUER, 'authorization_endpoint': ISSUER+'/authorize', 'token_endpoint': ISSUER+'/token', 'code_challenge_methods_supported': ['S256'], 'authorization_response_iss_parameter_supported': True}).encode())
        code = 'code-%d' % len(codes); codes[code] = q
        self.send(302, headers={'location': q['redirect_uri'] + '?' + urllib.parse.urlencode({'code': code, 'state': q['state'], 'iss': ISSUER})})
    def do_POST(self):
        f = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers['content-length'])).decode()))
        q = codes.pop(f['code'], None)
        if not q or b64(hashlib.sha256(f['code_verifier'].encode()).digest()) != q['code_challenge'] or self.headers['authorization'] != 'Basic ' + base64.b64encode(b'notes:secret').decode():
            return self.send(400, b'{}')
        claims = {'iss': ISSUER, 'aud': 'notes', 'sub': 'ann-1', 'exp': int(time.time()) + 300, 'nonce': q['nonce']}
        self.send(200, json.dumps({'id_token': '.'.join([b64(b'{}'), b64(json.dumps(claims).encode()), 'sig'])}).encode())
provider = ThreadingHTTPServer(('127.0.0.1', PORT + 1), P); threading.Thread(target=provider.serve_forever, daemon=True).start()

env = {'APP_DATABASE_URL': 'postgres://postgres:lab@127.0.0.1:55432/' + DB, 'APP_LISTEN': APP, 'APP_PUBLIC_URL': ORIGIN, 'APP_OIDC_ISSUER': ISSUER, 'APP_OIDC_CLIENT_ID': 'notes', 'APP_OIDC_CLIENT_SECRET': 'secret'}
app = subprocess.Popen([os.environ.get('NOTES_BIN', ROOT + '/target/debug/notes')], env=env, stderr=subprocess.PIPE)
failed = 0
def check(name, ok, info=''):
    global failed; failed += not ok; print(('PASS ' if ok else 'FAIL ') + name, '' if ok else info)
def req(host, method, path, headers={}, body=None):
    c = http.client.HTTPConnection(host, timeout=5); c.request(method, path, body, headers); r = c.getresponse()
    return r.status, r.headers, r.read()
try:
    for _ in range(500):
        try:
            if req(APP, 'GET', '/healthz')[0] == 200: break
        except OSError: time.sleep(.01)
    s, h, _ = req(APP, 'GET', '/auth/login'); flow = h['set-cookie'].split(';')[0]
    check('login redirects to the provider with a bound cookie', s == 302 and h['location'].startswith(ISSUER + '/authorize?') and flow.startswith('__Host-oidc=') and 'Secure; HttpOnly; SameSite=Lax' in h['set-cookie'], (s, str(h)))
    s, h2, _ = req(ISSUER[len('http://'):], 'GET', h['location'][len(ISSUER):]); callback = h2['location'][len(ORIGIN):]
    s, _, b = req(APP, 'GET', callback); check('a callback without the cookie is refused', s == 403, (s, b))
    s, h, b = req(APP, 'GET', callback, {'cookie': flow, 'sec-fetch-site': 'cross-site'})
    cookies = h.get_all('set-cookie') or []
    session = next((c.split(';')[0] for c in cookies if c.startswith('__Host-session=')), '')
    check('callback signs in, clears the flow cookie', s == 303 and h['location'] == '/' and session and any(c.startswith('__Host-oidc=;') for c in cookies), (s, str(h), b))
    s, _, b = req(APP, 'GET', callback, {'cookie': flow}); check('a replayed callback is refused', s == 403, (s, b))
    s, _, b = req(APP, 'GET', '/api/me', {'cookie': session}); check('/api/me knows the user', s == 200 and json.loads(b) == {'subject': 'ann-1'}, (s, b))
    for name, hdr in [('Sec-Fetch-Site', {'sec-fetch-site': 'cross-site'}), ('Origin', {'origin': 'https://evil.example'})]:
        s, _, b = req(APP, 'POST', '/auth/logout', {'cookie': session, **hdr}); check('cross-site POST refused by ' + name, s == 403, (s, b))
    s, _, b = req(APP, 'GET', '/api/me', {'cookie': session}); check('...and the session survived it', s == 200, (s, b))
    s, h, _ = req(APP, 'POST', '/auth/logout', {'cookie': session, 'sec-fetch-site': 'same-origin'}); check('logout clears the cookie', s == 303 and h['set-cookie'].startswith('__Host-session=;'), (s, str(h)))
    s, _, b = req(APP, 'GET', '/api/me', {'cookie': session}); check('the revoked session is dead', s == 401, (s, b))
    s, _, b = req(APP, 'POST', '/mcp', {'content-type': 'application/json', 'accept': 'application/json, text/event-stream', 'mcp-protocol-version': '2025-11-25', 'origin': ORIGIN}, '{"jsonrpc":"2.0","id":1,"method":"ping"}')
    check('MCP still answers beside sign-in', s == 200, (s, b))
finally:
    app.send_signal(signal.SIGTERM); _, err = app.communicate(timeout=10); provider.shutdown()
    check('the app exits cleanly', app.returncode == 0, app.returncode)
    if failed: print(err.decode()[-3000:])
print(f'{failed} FAILED' if failed else 'all passed')
sys.exit(bool(failed))
