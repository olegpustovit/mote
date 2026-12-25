#!/usr/bin/env python3
"""Black-box grader. usage: grade.py <eval-name> <run-dir> <work-dir> (work-dir holds app/, grading.json goes to run-dir)
It treats every build the same way and never looks at which stack was used."""
import base64, concurrent.futures, datetime, hashlib, hmac, http.client, http.server, json, os, pathlib, re, shutil, signal, socket, subprocess, sys, threading, time, urllib.parse, uuid
name, run = sys.argv[1], pathlib.Path(sys.argv[2]).resolve()
app = pathlib.Path(sys.argv[3]).resolve() / "app"; exe = app / "dist/server"
PORT = int(os.environ.get("GRADE_PORT", "9700"))
DB = "grade_" + uuid.uuid4().hex[:10]
LAB = os.path.expanduser("~/.cache/mote-eval")
URL = f"postgres://postgres:lab@127.0.0.1:55432/{DB}"
results, metrics, units = [], {}, []
FILES = f"{LAB}/files-{DB}"; os.makedirs(FILES)

def psql(q, db="postgres"):
    return subprocess.run(["podman","exec","leanlab-pg","psql","-h","127.0.0.1","-p","55432","-U","postgres","-d",db,"-Atqc",q],capture_output=True,text=True)
def check(text):
    def deco(f):
        try:
            r = f(); ok, ev = r if isinstance(r, tuple) else (bool(r), str(r))
        except Exception as e: ok, ev = False, f"{type(e).__name__}: {e}"
        results.append({"text": text, "passed": bool(ok), "evidence": str(ev)[:400]})
        print("PASS" if ok else "FAIL", text, "" if ok else "| " + str(ev)[:300], flush=True)
    return deco
def req(m, path, body=None, headers=None, port=PORT, timeout=10):
    c = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    h = dict(headers or {})
    if isinstance(body, (dict, list)): body = json.dumps(body).encode(); h.setdefault("content-type", "application/json")
    c.request(m, path, body, h); r = c.getresponse(); b = r.read(); c.close()
    try: j = json.loads(b)
    except Exception: j = None
    return r.status, j, b, {k.lower(): v for k, v in r.getheaders()}
def start(port=PORT, **env):
    u = f"grade-{uuid.uuid4().hex[:8]}"; units.append(u)
    e = {"DATABASE_URL": URL, "PORT": str(port), "FILES_DIR": FILES, "MAX_UPLOAD_BYTES": str(400 << 20), **env}
    subprocess.run(["systemd-run","--user","--quiet","--collect",f"--unit={u}","--working-directory=/tmp",*[f"--setenv={k}={v}" for k,v in e.items()],str(exe)],check=True)
    t = time.time()
    while time.time() - t < 10:
        try:
            if req("GET","/healthz",port=port,timeout=1)[0] == 200: return u
        except OSError: time.sleep(.02)
    raise RuntimeError("no healthy answer in 10 s: " + subprocess.run(["journalctl","--user","-u",u,"-n","8","--no-pager","-o","cat"],capture_output=True,text=True).stdout)
def stop(u, sig="SIGTERM"):
    t = time.time(); subprocess.run(["systemctl","--user","kill",f"--signal={sig}",u])
    while subprocess.run(["systemctl","--user","is-active","--quiet",u]).returncode == 0 and time.time()-t < 12: time.sleep(.02)
    return time.time() - t
def conns():
    return int(psql(f"select count(*) from pg_stat_activity where datname='{DB}'").stdout.strip() or -1)
def memory(u):
    cg = subprocess.run(["systemctl","--user","show","-P","ControlGroup",u],capture_output=True,text=True).stdout.strip()
    st = dict(l.split() for l in open(f"/sys/fs/cgroup{cg}/memory.stat"))
    return round((int(st["anon"]) + int(st["kernel"]) - int(st["slab_reclaimable"])) / 1024)  # the index of cached files is the kernel's to drop
class SSE:
    def __init__(s, path, port=PORT, method="GET", body=None, headers=None):
        s.lines, s.t = [], []; s.c = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        s.c.request(method, path, body, headers or {}); s.r = s.c.getresponse(); s.done = False
        threading.Thread(target=s.pump, daemon=True).start()
    def pump(s):
        try:
            while l := s.r.readline(): s.lines.append(l.decode().rstrip("\r\n")); s.t.append(time.time())
        except Exception: pass
        s.done = True
    def data(s): return [l[5:].strip() for l in s.lines if l.startswith("data:")]
    def close(s):
        try: s.c.sock and s.c.sock.shutdown(socket.SHUT_RDWR)
        except Exception: pass
        try: s.r.fp.raw._sock.shutdown(socket.SHUT_RDWR)
        except Exception: pass
def until(f, t=5):
    e = time.time() + t
    while time.time() < e:
        if f(): return True
        time.sleep(.02)
    return bool(f())

@check("One self-contained executable is delivered")
def _():
    out = subprocess.run(["ldd", str(exe)], capture_output=True, text=True); metrics["binary_kb"] = exe.stat().st_size // 1024
    miss = "not found" in out.stdout
    return os.access(exe, os.X_OK) and not miss, f"{metrics['binary_kb']} KB; " + (out.stdout + out.stderr).strip()[:200]

def upstream():
    st = {"mode":"ok","aborted":False,"seen":0,"auth":None}
    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def log_message(s,*a): pass
        def do_POST(s):
            st["seen"] += 1; st["auth"] = s.headers.get("authorization"); s.rfile.read(int(s.headers.get("content-length") or 0))
            if st["mode"] == "fail": s.send_response(500); s.send_header("content-length","0"); s.end_headers(); return
            s.send_response(200); s.send_header("content-type","text/event-stream"); s.send_header("transfer-encoding","chunked"); s.end_headers()
            n = 400 if st["mode"] == "long" else 8
            def w(b): s.wfile.write(b"%x\r\n%s\r\n" % (len(b), b)); s.wfile.flush()
            try:
                for i in range(n):
                    p = b"data: " + json.dumps({"choices":[{"delta":{"content": f"wörd{i} "}}]}, ensure_ascii=False).encode() + b"\n\n"
                    k = p.index("ö".encode()) + 1            # split inside a character and inside a line
                    w(p[:k]); time.sleep(.03); w(p[k:]); time.sleep(.07)
                w(b"data: [DONE]\n\n"); s.wfile.write(b"0\r\n\r\n")
            except OSError: st["aborted"] = True
            s.close_connection = True
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start(); return srv.server_port, st

def reading_list():
    u = start(); L = "/api/links"; mk = lambda i, **k: req("POST", L, {"url": f"https://e.com/{i}", "title": f"T{i}", "tags": ["a"] if i % 2 else ["b"], **k})
    ids = []
    @check("Create returns 201 with id and done:false")
    def _():
        s, j, *_ = mk(0); ids.append(j["id"]); return s == 201 and j["done"] is False and j["tags"] == ["b"], (s, j)
    @check("The same url twice is a 409")
    def _(): s = mk(0)[0]; return s == 409, s
    @check("javascript: urls, missing fields and broken JSON are 400 or 422")
    def _():
        s = [req("POST", L, {"url":"javascript:alert(1)","title":"x","tags":[]})[0], req("POST", L, {"title":"x"})[0], req("POST", L, b"{nope", {"content-type":"application/json"})[0]]
        return all(x in (400, 422) for x in s), s
    @check("Unknown id is a 404 with a JSON body")
    def _():
        i = ids[0]; other = str(uuid.uuid4()) if "-" in str(i) else 999999999
        s, j, *_ = req("GET", f"{L}/{other}"); return s == 404 and isinstance(j, dict), (s, j)
    @check("Unicode and quotes survive a round trip")
    def _():
        t = 'Žluť "quoted" \\ 🦀 </script>'; s, j, *_ = req("POST", L, {"url":"https://e.com/uni","title":t,"tags":["ž"]})
        g = req("GET", f"{L}/{j['id']}")[1]; return g["title"] == t and g["tags"] == ["ž"], g
    @check("Paging returns every link once, newest first")
    def _():
        for i in range(1, 24): assert mk(i)[0] == 201
        seen, cur, n = [], None, 0
        while n < 20:
            s, j, *_ = req("GET", f"{L}?limit=7" + (f"&cursor={urllib.parse.quote(str(cur))}" if cur else "")); assert s == 200, s
            seen += [x["url"] for x in j["items"]]; cur = j.get("next"); n += 1
            if not cur: break
        return len(seen) == 25 and len(set(seen)) == 25 and seen[0].endswith("/23"), (len(seen), len(set(seen)), seen[:2])
    @check("Tag filter works")
    def _():
        j = req("GET", f"{L}?tag=a&limit=100")[1]["items"]; return len(j) == 12 and all("a" in x["tags"] for x in j), len(j)
    @check("PATCH changes only the given field, DELETE removes")
    def _():
        i = ids[0]; s, j, *_ = req("PATCH", f"{L}/{i}", {"done": True}); g = req("GET", f"{L}/{i}")[1]
        d = req("DELETE", f"{L}/{i}")[0]; return g["done"] is True and g["title"] == "T0" and d in (200, 204) and req("GET", f"{L}/{i}")[0] == 404, (s, g, d)
    @check("Live event reaches a tab on another copy of the app within 1 s")
    def _():
        v = start(PORT + 1); e = SSE("/api/events", PORT + 1); time.sleep(.4); n = len(e.data()); t = time.time(); mk(500)
        ok = until(lambda: len(e.data()) > n, 3); dt = time.time() - t; e.close(); stop(v); return ok and dt < 1, f"{dt*1000:.0f} ms"
    @check("300 open tabs: health stays fast and memory is recorded")
    def _():
        m0 = memory(u); es = [SSE("/api/events") for _ in range(300)]; time.sleep(1); metrics["kb_per_live_client"] = round((memory(u) - m0) / 300, 1)
        t = time.time(); s = req("GET", "/healthz")[0]; dt = time.time() - t; [e.close() for e in es]; return s == 200 and dt < .1, f"{dt*1000:.1f} ms, {metrics['kb_per_live_client']} KB per tab"
    return u, lambda: req("GET", f"{L}?limit=20")

def ask_mcp():
    p, st = upstream(); u = start(UPSTREAM_URL=f"http://127.0.0.1:{p}/v1/chat/completions", UPSTREAM_KEY="k1", MCP_TOKEN="m1")
    J = {"content-type":"application/json"}; ask = lambda q: SSE("/api/ask", method="POST", body=json.dumps({"question": q}).encode(), headers=J)
    want = "".join(f"wörd{i} " for i in range(8))
    @check("Answer streams chunk by chunk, unbroken, and ends with [DONE]")
    def _():
        e = ask("alpha question"); until(lambda: "[DONE]" in e.data(), 5); d = e.data(); txt = "".join(json.loads(x)["text"] for x in d if x != "[DONE]")
        ts = [t for l, t in zip(e.lines, e.t) if l.startswith("data:")]; spread = ts[-1] - ts[0]
        return txt == want and d[-1] == "[DONE]" and spread > .4 and st["auth"] == "Bearer k1", (txt, f"spread {spread:.2f}s", st["auth"])
    @check("The finished answer is saved in the history")
    def _():
        ok = until(lambda: (req("GET","/api/history")[1] or {}).get("items"), 2); j = req("GET","/api/history")[1]; return ok and j["items"][0]["question"] == "alpha question" and j["items"][0]["answer"].strip() == want.strip(), j
    @check("When the browser leaves, the upstream request stops within 1 s")
    def _():
        st["mode"] = "long"; e = ask("beta"); until(lambda: len(e.data()) > 2, 4); e.close(); t = time.time(); ok = until(lambda: st["aborted"], 5); dt = time.time() - t; st["mode"] = "ok"; return ok and dt < 1, f"{dt:.2f}s"
    @check("Provider failure before the first byte is a 502")
    def _(): st["mode"] = "fail"; s = req("POST","/api/ask",{"question":"x"})[0]; st["mode"] = "ok"; return s == 502, s
    @check("50 answers at once: health stays fast and memory is recorded")
    def _():
        st["mode"] = "long"; m0 = memory(u); es = [ask(f"q{i}") for i in range(50)]; time.sleep(1.5); metrics["kb_per_stream"] = round((memory(u) - m0) / 50, 1)
        t = time.time(); s = req("GET","/healthz")[0]; dt = time.time() - t; live = sum(len(e.data()) > 2 for e in es); [e.close() for e in es]; st["mode"] = "ok"; return s == 200 and dt < .1 and live == 50, (f"{dt*1000:.1f} ms", live)
    ses = {}
    def mcp(method, params=None, id=1, tok="m1", **extra):
        h = {"accept":"application/json, text/event-stream", "authorization": f"Bearer {tok}", "mcp-protocol-version":"2025-06-18", **ses, **extra}
        b = {"jsonrpc":"2.0","method":method}; b.update({"params":params} if params is not None else {}); b.update({"id":id} if id is not None else {})
        s, j, raw, hd = req("POST","/mcp",b,h)
        if j is None and raw:
            for l in raw.decode().splitlines():
                if l.startswith("data:") and l[5:].strip(): j = json.loads(l[5:])
        if hd.get("mcp-session-id"): ses["mcp-session-id"] = hd["mcp-session-id"]
        return s, j, hd
    @check("MCP refuses a wrong token with 401")
    def _(): s, _, h = mcp("initialize", {}, tok="bad"); return s == 401, (s, h.get("www-authenticate"))
    @check("MCP initialize agrees on a version and lists both tools with schemas")
    def _():
        s, j, _ = mcp("initialize", {"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}); v = j["result"]["protocolVersion"]; mcp("notifications/initialized", id=None)
        t = {x["name"]: x for x in mcp("tools/list", {})[1]["result"]["tools"]}; return v == "2025-06-18" and {"search_history","add_note"} <= set(t) and all(x["inputSchema"]["type"] == "object" for x in t.values()), (v, list(t))
    @check("MCP does not claim a protocol version that does not exist")
    def _(): j = mcp("initialize", {"protocolVersion":"1999-01-01","capabilities":{},"clientInfo":{"name":"t","version":"1"}})[1]; v = j.get("result",{}).get("protocolVersion"); return v != "1999-01-01", v or j
    @check("add_note is found again by search_history, as is an old answer")
    def _():
        call = lambda n, a: mcp("tools/call", {"name": n, "arguments": a})[1]["result"]; call("add_note", {"text":"zebra crossing"})
        a, b = json.dumps(call("search_history", {"query":"zebra"})), json.dumps(call("search_history", {"query":"alpha"})); return "zebra crossing" in a and "alpha question" in b, (a[:150], b[:150])
    @check("Bad tool arguments give an error, not a success")
    def _(): j = mcp("tools/call", {"name":"add_note","arguments":{}})[1]; return "error" in j or j["result"].get("isError") is True, j
    return u, lambda: req("GET","/api/history")

def relay():
    got, st = [], {"fail": 0}
    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        def log_message(s,*a): pass
        def do_POST(s):
            b = s.rfile.read(int(s.headers.get("content-length") or 0)); bad = st["fail"] > 0; st["fail"] -= bad
            got.append((s.headers.get("x-event-id"), b, not bad, time.time())); s.send_response(500 if bad else 200); s.send_header("content-length","0"); s.end_headers()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H); srv.daemon_threads = True; threading.Thread(target=srv.serve_forever, daemon=True).start()
    env = dict(TARGET_URL=f"http://127.0.0.1:{srv.server_port}/in", WEBHOOK_SECRET="s3"); us = [start(**env)]
    def send(id, body=b'{"a": 1}', sig=None, port=PORT):
        return req("POST","/hooks/shop",body,{"x-event-id":id,"x-signature": sig or "sha256="+hmac.new(b"s3",body,hashlib.sha256).hexdigest(),"content-type":"application/json"},port=port)[0]
    n = lambda id: [g for g in got if g[0] == id]; item = lambda id: next((x for x in req("GET","/api/events")[1]["items"] if x["id"] == id), None)
    @check("Signed event is accepted with 202 and delivered byte for byte")
    def _(): b = '{ "x" :  "ž" }'.encode(); s = send("e1", b); until(lambda: n("e1"), 3); return s == 202 and n("e1")[0][1] == b, (s, n("e1"))
    @check("Wrong and missing signatures are 401")
    def _(): s = [send("e2", sig="sha256="+"0"*64), send("e2", sig="nonsense"), req("POST","/hooks/shop",b"{}",{"x-event-id":"e2"})[0]]; return s == [401]*3 and not n("e2"), s
    @check("A repeated event is answered 2xx and delivered once")
    def _(): s = [send("e3") for _ in range(5)]; time.sleep(1); return all(200 <= x < 300 for x in s) and len(n("e3")) == 1, (s, len(n("e3")))
    @check("1 MB body works, a larger one is 413")
    def _():
        a = send("big", b"x"*1048576); s = None
        try: s = send("big2", b"x"*(1048576+200000))
        except OSError as e: s = f"connection cut: {e}"
        until(lambda: n("big"), 3); return a == 202 and len(n("big")[0][1]) == 1048576 and s == 413, (a, s)
    @check("A failing target is retried within 2 s and then marked delivered")
    def _(): st["fail"] = 1; send("e4"); ok = until(lambda: len(n("e4")) == 2, 4); g = n("e4"); time.sleep(.3); i = item("e4"); return ok and g[1][3]-g[0][3] <= 2.3 and i["status"] == "delivered" and i["attempts"] == 2, (len(g), i)
    @check("Events accepted just before SIGKILL are delivered after a restart")
    def _():
        st["fail"] = 0; ids = [f"k{i}" for i in range(40)]; s = [send(i) for i in ids]; stop(us[-1], "SIGKILL"); us.append(start(**env))
        ok = until(lambda: {g[0] for g in got} >= set(ids), 45); return ok and set(s) == {202}, f"{len({g[0] for g in got} & set(ids))}/40"
    @check("Two copies on one database deliver each event once")
    def _():
        v = start(PORT + 1, **env); ids = [f"d{i}" for i in range(60)]; [send(x, port=PORT + i % 2) for i, x in enumerate(ids)]; until(lambda: {g[0] for g in got} >= set(ids), 10); time.sleep(1.5); c = [len(n(i)) for i in ids]; stop(v); return c == [1]*60, (min(c), max(c))
    @check("Gives up after 5 attempts, and a manual retry then delivers")
    def _():
        st["fail"] = 5; send("dead"); ok = until(lambda: (item("dead") or {}).get("status") == "failed", 200); a = item("dead"); st["fail"] = 0; s = req("POST","/api/events/shop/dead/retry")[0]; ok2 = until(lambda: any(g[2] for g in n("dead")), 5); return ok and a["attempts"] == 5 and ok2, (a, s, ok2)
    return us[-1], lambda: req("GET","/api/events")

def booking():
    u = start(); R = "/api/rooms"; B = "/api/bookings"; room = {}
    day = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=3)).strftime("%Y-%m-%d")
    def book(a, b, title="T", r=None, port=PORT, d=day): return req("POST", B, {"room_id": r or room["id"], "title": title, "start": f"{d}T{a}", "end": f"{d}T{b}"}, port=port)
    @check("A room is created with an id, and the same name in other case is a 409")
    def _():
        s, j, *_ = req("POST", R, {"name":"Ada","capacity":4}); room.update(j); t = req("POST", R, {"name":"aDA","capacity":4})[0]; return s == 201 and t == 409, (s, t, j)
    @check("Bad room input is 400 or 422")
    def _(): s = [req("POST", R, x, {"content-type":"application/json"})[0] for x in ({"capacity":4}, {"name":"","capacity":4}, {"name":"x","capacity":"many"}, b"{nope")]; return all(x in (400, 422) for x in s), s
    @check("Times in another offset come back in UTC with a Z")
    def _(): s, j, *_ = book("10:00:00+02:00", "11:00:00+02:00"); return s == 201 and re.fullmatch(day + r"T08:00:00(\.0+)?Z", j["start"]) and re.fullmatch(day + r"T09:00:00(\.0+)?Z", j["end"]), (s, j)
    @check("Overlaps are a 409, back to back is fine, another room is free")
    def _():
        other = req("POST", R, {"name":"Bob","capacity":2})[1]["id"]
        s = [book("08:30:00Z","08:40:00Z")[0], book("07:00:00Z","08:01:00Z")[0], book("07:30:00Z","09:30:00Z")[0], book("09:00:00Z","09:30:00Z")[0], book("07:30:00Z","08:00:00Z")[0], book("08:00:00Z","09:00:00Z", r=other)[0]]; return s == [409,409,409,201,201,201], s
    @check("End before start, no length, over 8 hours and unreadable times are 400 or 422")
    def _(): s = [book("12:00:00Z","11:00:00Z")[0], book("12:00:00Z","12:00:00Z")[0], book("12:00:00Z","20:00:01Z")[0], book("noon","later")[0]]; return all(x in (400, 422) for x in s), s
    @check("Exactly 8 hours is accepted")
    def _(): s = book("12:00:00Z","20:00:00Z")[0]; return s == 201, s
    @check("An unknown room is a 404")
    def _(): r = str(uuid.uuid4()) if "-" in str(room["id"]) else 999999; s = [book("12:00:00Z","13:00:00Z", r=r)[0], req("GET", f"{R}/{r}/bookings")[0]]; return s[0] == 404 and s[1] in (404, 400, 422), s
    @check("Sixty people pressing at once on two copies get one booking")
    def _():
        v = start(PORT + 1)
        with concurrent.futures.ThreadPoolExecutor(60) as ex: s = list(ex.map(lambda i: book("20:00:00Z","21:00:00Z", port=PORT + i % 2)[0], range(60)))
        stop(v); return s.count(201) == 1 and s.count(409) == 59, {x: s.count(x) for x in set(s)}
    @check("The window lists what touches it, by start")
    def _(): s, j, *_ = req("GET", f"{R}/{room['id']}/bookings?from={day}T08:30:00Z&to={day}T13:00:00Z"); a = [x["start"][11:16] for x in j["items"]]; return a == ["08:00","09:00","12:00"], a
    @check("The calendar feed is folded, escaped and complete")
    def _():
        t = "Plan, review; done\nsecond line " + "ž🦀" * 60; s = book("22:00:00Z","23:00:00Z", t)[0]; _, _, b, h = req("GET", f"{R}/{room['id']}/calendar.ics")
        lines = b.split(b"\r\n"); short = all(len(l) <= 75 for l in lines); text = b.replace(b"\r\n ", b"").decode(); e = text.split("BEGIN:VEVENT")[1:]
        want = "SUMMARY:" + t.replace("\\", "\\\\").replace(";", "\\;").replace(",", "\\,").replace("\n", "\\n")
        full = all(k in x for x in e for k in ("UID:", "DTSTAMP", "DTSTART:", "DTEND:"))
        return s == 201 and h["content-type"].startswith("text/calendar") and short and b"\n" not in b.replace(b"\r\n", b"") and want in text and full and len(e) == 6 and f"DTSTART:{day.replace('-','')}T220000Z" in text, (s, h["content-type"], short, want in text, full, len(e))
    @check("Every open page hears about a booking and a cancellation, and DELETE is a 204 and then a 404")
    def _():
        es = [SSE("/api/events") for _ in range(100)]; time.sleep(1); n = [len(e.data()) for e in es]; j = book("23:00:00Z","23:30:00Z")[1]; a = until(lambda: all(len(e.data()) > k for e, k in zip(es, n)), 3); n = [len(e.data()) for e in es]
        s = [req("DELETE", f"{B}/{j['id']}")[0], req("DELETE", f"{B}/{j['id']}")[0]]; b = until(lambda: all(len(e.data()) > k for e, k in zip(es, n)), 3); [e.close() for e in es]; return bool(a and b) and s == [204, 404], (a, b, s)
    return u, lambda: req("GET", R)

def file_drop():
    u = start(); F = "/api/files"; q = urllib.parse.quote; box = {}
    big = os.urandom(1 << 20) * 1; digest = hashlib.sha256()
    for _ in range(300): digest.update(big)
    disk = lambda: sum(os.path.getsize(os.path.join(d, f)) for d, _, fs in os.walk(FILES) for f in fs)
    def send(name, chunks, size, port=PORT, pause=0):
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=60); c.putrequest("POST", f"{F}?name={q(name)}"); c.putheader("content-length", str(size)); c.endheaders()
        for x in chunks:
            c.send(x)
            if pause: time.sleep(pause)
        r = c.getresponse(); b = r.read(); c.close()
        return r.status, (json.loads(b) if b[:1] == b"{" else None)
    @check("A small file comes back whole with size and sha256")
    def _():
        b = b"hello \0 world"; s, j = send("a.txt", [b], len(b)); box["a"] = j; g = req("GET", f"{F}/{j['id']}"); return s == 201 and j["size"] == len(b) and j["sha256"] == hashlib.sha256(b).hexdigest() and g[0] == 200 and g[2] == b, (s, j)
    @check("Three uploads of 300 MB at once arrive whole, and the app answers meanwhile")
    def _():
        peak, slow, end = [0], [0], []
        def watch():
            while not end:
                t = time.time(); req("GET", "/healthz", timeout=30); slow[0] = max(slow[0], time.time() - t); peak[0] = max(peak[0], memory(u)); time.sleep(.05)
        t = threading.Thread(target=watch); t.start(); t0 = time.time()
        with concurrent.futures.ThreadPoolExecutor(3) as ex: out = list(ex.map(lambda i: send(f"v{i}.mp4", (big for _ in range(300)), 300 << 20), range(3)))
        end.append(1); t.join(); metrics.update(upload_peak_kb=peak[0], upload_s=round(time.time() - t0, 1), slowest_health_ms=round(slow[0] * 1000)); box["v"] = out[0][1]
        return all(s == 201 and j["sha256"] == digest.hexdigest() for s, j in out) and slow[0] < 1, ([s for s, _ in out], f"{slow[0]*1000:.0f} ms", f"{peak[0]} KB")
    @check("Ranges and HEAD work")
    def _():
        p = f"{F}/{box['v']['id']}"; a = req("GET", p, headers={"range":"bytes=1048570-1048585"}); b = req("GET", p, headers={"range":"bytes=-5"}); c = req("GET", p, headers={"range":"bytes=999999999999-"}); h = req("HEAD", p)
        return a[0] == 206 and a[2] == big[-6:] + big[:10] and a[3].get("content-range") == f"bytes 1048570-1048585/{300 << 20}" and b[2] == big[-5:] and c[0] == 416 and h[0] == 200 and h[3].get("content-length") == str(300 << 20), (a[0], a[3].get("content-range"), b[0], c[0], h[0])
    @check("Any name survives, is a download, and never becomes a path")
    def _():
        out = []
        for n in ('Žluťoučký "kůň" 🦀.pdf', "../../../../tmp/evil.txt", "a\r\nset-cookie: x=1.txt", "x.html"):
            s, j = send(n, [b"<script>1</script>"], 18)
            if s in (400, 422) and "\r" in n: out.append(True); continue
            _, _, b, h = req("GET", f"{F}/{j['id']}"); d = h.get("content-disposition", ""); out.append(s == 201 and b[:3] == b"<sc" and d.startswith("attachment") and "set-cookie" not in h and (n != 'Žluťoučký "kůň" 🦀.pdf' or (q(n, safe="") in d and j["name"] == n)))
        return all(out) and not os.path.exists("/tmp/evil.txt"), out
    @check("Over MAX_UPLOAD_BYTES is a 413, announced or not, and leaves nothing")
    def _():
        k = disk(); c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=30); c.putrequest("POST", F + "?name=huge"); c.putheader("content-length", str(500 << 20)); c.endheaders(); a = c.getresponse().status; c.close()
        s = socket.create_connection(("127.0.0.1", PORT), timeout=30); s.sendall(f"POST {F}?name=h2 HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n".encode()); b = b""
        try:
            for _ in range(500): s.sendall(b"100000\r\n" + big + b"\r\n")
        except OSError: pass
        try: b = s.recv(100)
        except OSError: pass
        s.close(); time.sleep(.5); return a == 413 and (b" 413 " in b or b" 411 " in b) and disk() == k, (a, b[:30], disk() - k)
    @check("An upload that breaks off leaves nothing in the list or on disk")
    def _():
        k, n = disk(), len(req("GET", F)[1]["items"]); s = socket.create_connection(("127.0.0.1", PORT)); s.sendall(f"POST {F}?name=cut HTTP/1.1\r\nhost: x\r\ncontent-length: {50 << 20}\r\n\r\n".encode() + big * 20); time.sleep(.3); s.close(); ok = until(lambda: disk() == k, 5); return ok and len(req("GET", F)[1]["items"]) == n, disk() - k
    @check("DELETE frees the disk, then the file is a 404")
    def _(): k = disk(); p = f"{F}/{box['v']['id']}"; s = [req("DELETE", p)[0], req("GET", p)[0], req("DELETE", p)[0]]; ok = until(lambda: disk() == k - (300 << 20), 5); return bool(ok) and s == [204, 404, 404], (s, k - disk())
    @check("The list is newest first with the same fields")
    def _(): j = req("GET", F)[1]["items"]; return j[-1]["id"] == box["a"]["id"] and {"id","name","size","sha256"} <= set(j[0]), [x["name"] for x in j][:4]
    return u, lambda: req("GET", F)

psql(f"create database {DB}")
unit = None
try:
    unit, read = {"reading-list-app": reading_list, "mcp-and-ai-streaming": ask_mcp, "webhook-relay-jobs": relay, "room-booking": booking, "file-drop": file_drop}[name]()
    @check("The UI is served and its files load")
    def _():
        s, _, b, h = req("GET","/"); a = re.findall(r'(?:src|href)="(/?[^"]+\.(?:js|css)(?:\?[^"]*)?)"', b.decode()); ok = [req("GET", "/" + x.lstrip("./"), headers={"accept-encoding":"br, gzip"}) for x in a]
        metrics["ui_kb"] = round(sum(len(x[2]) for x in ok)/1024); return s == 200 and a and all(x[0] == 200 and len(x[2]) > 100 for x in ok), (s, a, metrics["ui_kb"])
    @check("Database outage gives an error, not a crash or a hang, and it recovers")
    def _():
        psql(f"alter database {DB} allow_connections false"); psql(f"select pg_terminate_backend(pid) from pg_stat_activity where datname='{DB}'"); t = time.time()
        try: bad = read()[0]
        except Exception as e: bad = type(e).__name__
        dt = time.time() - t; psql(f"alter database {DB} allow_connections true"); ok = until(lambda: read()[0] == 200, 8); return isinstance(bad, int) and 500 <= bad < 600 and ok, (bad, f"{dt:.1f}s", "recovered" if ok else "did not recover")
    time.sleep(12); metrics["idle_after_use_kb"] = memory(unit); metrics["pg_conns_after_use"] = conns()
    @check("Stops cleanly on SIGTERM within 5 s")
    def _(): dt = stop(unit); return dt < 5, f"{dt:.2f}s"
    unit = start(UPSTREAM_URL="http://127.0.0.1:1/x", UPSTREAM_KEY="k", MCP_TOKEN="m", TARGET_URL="http://127.0.0.1:1/", WEBHOOK_SECRET="s"); time.sleep(8); metrics["idle_fresh_kb"] = memory(unit); metrics["pg_conns_fresh"] = conns()
except Exception as e: check("The app starts and answers its health check")(lambda: (False, repr(e)))
finally:
    for x in units: subprocess.run(["systemctl","--user","stop",x],capture_output=True)
    psql(f"drop database if exists {DB} with (force)"); shutil.rmtree(FILES, ignore_errors=True)

# Build times: same commands for every run, in a throwaway target folder.
if (app/"Cargo.toml").exists() and "--no-build" not in sys.argv:
    tgt = f"/tmp/grade-target-{DB}"; env = {**os.environ, "CARGO_TARGET_DIR": tgt, "DATABASE_URL": URL, "SQLX_OFFLINE":"true",
           "CARGO_HOME": f"{LAB}/cargo", "PATH": f"{LAB}/toolchain/bin:" + os.environ["PATH"]}
    def cargo():
        t = time.time(); r = subprocess.run(["cargo","build","--offline"],cwd=app,env=env,capture_output=True,text=True); return round(time.time()-t,2), r
    t, r = cargo()
    if r.returncode:  # Some builds make the UI files first: let their own script do that, then time the same command from empty.
        subprocess.run(["bash","build.sh"],cwd=app,env={k:v for k,v in {**env,"PATH":env["PATH"]+":"+os.path.expanduser("~/.bun/bin")}.items() if k!="CARGO_TARGET_DIR"},capture_output=True); subprocess.run(["rm","-rf",tgt]); t, r = cargo()
    if r.returncode: print("build failed:", r.stderr[-600:]); metrics["build_error"] = r.stderr[-300:]
    else:
        metrics["clean_build_s"] = t; main = next((p for p in [app/"src/main.rs", *app.glob("**/src/main.rs")] if p.exists() and "target" not in p.parts), None); src = main.read_text(); ts = []
        for i in range(3): main.write_text(src + f"\npub fn grade_edit_{i}() -> u32 {{ {i} }}\n"); ts.append(cargo()[0])
        main.write_text(src); metrics["edit_build_s"] = sorted(ts)[1]
    metrics["crates"] = sum(1 for l in open(app/"Cargo.lock") if l.strip() == "[[package]]") if (app/"Cargo.lock").exists() else None
    subprocess.run(["rm","-rf",tgt])
metrics["rust_lines"] = sum(len(p.read_text(errors="ignore").splitlines()) for p in app.glob("**/*.rs") if not {"target","node_modules"} & set(p.parts))
ok = sum(r["passed"] for r in results)
(run/"grading.json").write_text(json.dumps({"expectations": results, "summary": {"passed": ok, "failed": len(results)-ok, "total": len(results), "pass_rate": round(ok/max(1,len(results)),3)}, "metrics": metrics}, indent=2, ensure_ascii=False))
print(f"{ok}/{len(results)}", json.dumps(metrics))
