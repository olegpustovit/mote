#!/bin/bash
# On the lab host: MOTE_DB=<dedicated db> MOTE_PORT=<two free ports' base> bench/mcp/run.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${MOTE_DB:?set MOTE_DB to your lab database}" "${MOTE_PORT:?set MOTE_PORT to a free port}"
uptime
uname -sm
rustc -V
bench/build-static.sh
stat -c 'Notes static release: %s bytes' bench/out/notes
export APP_DATABASE_URL="postgres://postgres:lab@127.0.0.1:55432/$MOTE_DB" APP_LISTEN="127.0.0.1:$MOTE_PORT"
pid=
trap 'if [[ -n "$pid" ]]; then kill "$pid"; wait "$pid" || true; fi' EXIT
for i in {1..5}; do
    bench/out/notes >target/mcp-notes.log 2>&1 & pid=$!
    for _ in {1..100}; do
        if grep -q '"ready"' target/mcp-notes.log; then break; fi
        if ! kill -0 "$pid"; then cat target/mcp-notes.log; exit 1; fi
        sleep .02
    done
    grep -q '"ready"' target/mcp-notes.log
    awk '/^(Private_Clean|Private_Dirty|Anonymous):/ { print }' /proc/"$pid"/smaps_rollup
    kill "$pid"; wait "$pid"; pid=
done
cargo build --quiet --release --manifest-path bench/mcp/Cargo.toml
addr=127.0.0.1:$((MOTE_PORT+1))
bench/mcp/target/release/mcp-probe "$addr" & pid=$!
python3 - "$addr" <<'PY'
import http.client
import json
import sys
import time

conn = http.client.HTTPConnection(sys.argv[1], timeout=2)
for i in range(100):
    try:
        conn.connect()
        break
    except ConnectionRefusedError:
        time.sleep(0.02)
else:
    raise SystemExit('probe did not start')


def stats():
    conn.request('GET', '/stats')
    return tuple(map(int, conn.getresponse().read().split()))


for method, params in [('tools/list', {}), ('tools/call', {'name': 'tool_89', 'arguments': {'amount': 1.25, 'memo': 'paid'}})]:
    body = json.dumps(dict(jsonrpc='2.0', id=1, method=method, params=params))

    def request():
        conn.request('POST', '/mcp', body, {'Content-Type': 'application/json', 'Accept': '*/*', 'MCP-Protocol-Version': '2025-11-25'})
        reply = conn.getresponse()
        assert reply.status == 200
        return reply.read()

    result = json.loads(request())['result']
    if method == 'tools/list':
        assert len(result['tools']) == 90
    else:
        assert 'structuredContent' in result and not result['isError']
    for _ in range(200):
        request()
    stats()
    for _ in range(5):
        for _ in range(10000):
            request()
        n, alloc, ns = stats()
        assert n == 10000
        print(f'{method}: {alloc} allocations, {ns} ns / {n} requests = {alloc/n:.2f} allocations/request, {ns/n:.1f} ns/request')
PY
