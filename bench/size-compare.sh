#!/bin/bash
# Compare Notes snapshots from size-history.sh, with MOTE_SIZE_COUNTS set to both refs.
# Usage: flock -o ~/.cache/mote-bench.lock bash bench/size-compare.sh BASE CANDIDATE
# Use a dedicated MOTE_DB already seeded by torture.py, and a free MOTE_PORT.
set -euo pipefail
cd "$(dirname "$0")/.."
(( $# == 2 )) || { echo 'pass baseline and candidate refs' >&2; exit 2; }
db=${MOTE_DB:?set MOTE_DB to your benchmark database}
port=${MOTE_PORT:?set MOTE_PORT to a free port}
base=$1 candidate=$2 root=target/size/history
[[ -z $(ss -ltnH "sport = :$port") ]] || { echo "port $port is in use" >&2; exit 2; }
mkdir -p bench/out
for ref in "$base" "$candidate"; do
    sha256sum "$root/$ref/notes.release" "$root/$ref/notes.count"
done
for kind in release count; do
    if cmp -s "$root/$base/notes.$kind" "$root/$candidate/notes.$kind"; then
        echo "$kind binaries are byte-identical" >&2; exit 1
    fi
done
cargo build -j8 -q --release -p load
ulimit -Sn 4096
log=$(mktemp)
p=
trap 'if [[ -n "$p" ]]; then kill -TERM "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; fi; rm -f -- "$log"' EXIT
failed=0
for ref in "$base" "$candidate"; do
    printf '\n== allocations %s ==\n' "$ref"
    APP_DATABASE_URL="postgres://postgres:lab@127.0.0.1:55432/$db" APP_LISTEN="127.0.0.1:$port" \
        taskset -c 0,1 "$root/$ref/notes.count" >"$log" 2>&1 &
    p=$!
    for _ in {1..100}; do
        if curl -sf --max-time 1 -o /dev/null "http://127.0.0.1:$port/healthz"; then break; fi
        kill -0 "$p" || { cat "$log"; exit 1; }
        sleep .02
    done
    curl -sf --max-time 1 -o /dev/null "http://127.0.0.1:$port/healthz" || { cat "$log"; exit 1; }
    for path in /api/notes/n5 /api/notes; do
        result=$(timeout 30s target/release/load "127.0.0.1:$port" count "$path" 4000)
        printf '%s\n' "$result"
        [[ $result == *' (0 allocations across 4000 reads)' ]] || failed=1
    done
    kill -TERM "$p"; wait "$p"; p=
done
for ref in "$base" "$candidate" "$candidate" "$base"; do
    printf '\n== speed %s ==\n' "$ref"
    cp "$root/$ref/notes.release" bench/out/notes
    podman exec -e PGPASSWORD=lab leanlab-pg psql -h 127.0.0.1 -p 55432 -U postgres "$db" -qc 'VACUUM (ANALYZE) notes'
    uptime
    timeout 110s bash bench/speed.sh | tee "$log"
    uptime
    awk '
        BEGIN { floor["/healthz"]=180000; floor["/api/notes/n5"]=75000; floor["/api/notes"]=43000 }
        $1 in floor {
            path=$1; seen[path]++; sub(/^rps=/,"",$3)
            if ($3+0 < floor[path] || $NF != "errors=0") {
                printf "%s missed the floor of %d rps with no errors\n", path, floor[path]
                wrong=1
            }
        }
        END { for (path in floor) if (seen[path] != 1) wrong=1; exit wrong }
    ' "$log" || failed=1
done
exit "$failed"
