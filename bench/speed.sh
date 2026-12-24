#!/bin/bash
# speed.sh [port]: load, memory and wakeups for bench/out/notes pinned to one physical core
set -euo pipefail; cd "$(dirname "$0")/.."; DB="${MOTE_DB:-lab}"; URL="postgres://postgres:lab@127.0.0.1:55432/$DB"
cargo build -q --release -p load; n=notes; p=${1:-${MOTE_PORT:-9230}}; export APP_DB_MAX=${APP_DB_MAX:-8} APP_DATABASE_URL=$URL APP_LISTEN=127.0.0.1:$p
mem(){ awk -v t="$1" '/^Rss:/{r=$2}/^Pss:/{s=$2}/^Private_Dirty:/{d=$2}END{printf "%-22s rss=%dK pss=%dK dirty=%dK ",t,r,s,d}' /proc/$P/smaps_rollup; echo "threads=$(ls /proc/$P/task | wc -l) pgconns=$(podman exec -e PGPASSWORD=lab leanlab-pg psql -h 127.0.0.1 -p 55432 -U postgres $DB -Atc "select count(*) from pg_stat_activity where backend_type='client backend' and datname=current_database() and pid<>pg_backend_pid()")"; }
t0=$(date +%s%N); taskset -c 0,1 bench/out/$n >bench/out/$n.log 2>&1 & P=$!
trap 'kill -TERM "$P" 2>/dev/null || true; wait "$P" 2>/dev/null || true' EXIT
until curl -sf -o /dev/null localhost:$p/healthz 2>/dev/null; do kill -0 "$P"; sleep 0.002; done; echo "== $n start_to_healthz_ms=$(( ($(date +%s%N)-t0)/1000000 )) exe=$(stat -c %s bench/out/$n)"
sleep 1; mem fresh
for r in /healthz /assets/app-1a2b3c4d.js /api/notes/n5 /api/notes POST:/api/notes; do taskset -c 4-15 target/release/load 127.0.0.1:$p $r 32 4; done
mem after-load
# Let query buffers and pooled database connections age out before sampling HTTP holds.
sleep 9; mem before-500-idle-conns
taskset -c 4-15 target/release/load 127.0.0.1:$p hold 500 4 & holder=$!
sleep 2; mem with-500-idle-conns; wait "$holder"; sleep 9; mem idle-9s-after
w0=$(cat /proc/$P/task/*/status | awk '/^voluntary/{s+=$2}END{print s}'); sleep 5; w1=$(cat /proc/$P/task/*/status | awk '/^voluntary/{s+=$2}END{print s}'); echo "idle wakeups/5s=$((w1-w0))"
kill -TERM "$P"; wait "$P"; trap - EXIT; echo "exit=0"
podman exec -e PGPASSWORD=lab leanlab-pg psql -h 127.0.0.1 -p 55432 -U postgres $DB -qc "delete from notes where title='load'"
