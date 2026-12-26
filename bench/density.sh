#!/bin/bash
# density.sh [copies] [port0]: distinct binaries in one cgroup, after traffic and 10 s idle.
# Set MOTE_DENSITY_DETAILS=1 for fd counts and per-mapping anonymous memory.
# Set MOTE_DENSITY_IDLE_SECONDS=60 to sample after a full minute.
# Set MOTE_DENSITY_TIMELINE=1 as well to sample mappings before traffic.
set -euo pipefail
cd "$(dirname "$0")/.."
DB="${MOTE_DB:-lab}"
URL="postgres://postgres:lab@127.0.0.1:55432/$DB"
cd bench/out
n=${1:-40}
p0=${2:-9500}
taken=$(ss -ltnH "sport > :$p0 and sport <= :$((p0+n))")
[[ -z $taken ]] || { echo "ports in use between $((p0+1)) and $((p0+n)):" >&2; echo "$taken" >&2; exit 2; }
copies=$(mktemp -d "$PWD/copies.XXXXXX")
u=mote-$BASHPID-$n
trap 'systemctl --user stop "$u" 2>/dev/null || true; rm -rf "$copies"' EXIT
{
    printf 'export APP_DATABASE_URL=%q\n' "$URL"
    for i in $(seq "$n"); do
        cp notes "$copies/notes.$i"
        printf 'APP_LISTEN=127.0.0.1:%s %q >/dev/null 2>&1 &\n' "$((p0+i))" "$copies/notes.$i"
    done
    echo 'exec sleep 1000'
} > "$copies/run.sh"
# Flush the copied files so smaps can distinguish dirty app pages from recent file writes.
if [[ ${MOTE_DENSITY_DETAILS:-0} == 1 ]]; then sync -d "$copies"/notes.*; fi
systemd-run --user --quiet --unit "$u" --collect --working-directory="$PWD" bash "$copies/run.sh"
sleep 2
cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$u")
st() {
    awk -v t="$1" '{m[$1]=$2}END{printf "  %-18s anon=%dK kernel=%dK (stack=%dK pt=%dK slab=%dK percpu=%dK) sock=%dK => unreclaimable %dK\n",t,m["anon"]/1024,m["kernel"]/1024,m["kernel_stack"]/1024,m["pagetables"]/1024,m["slab"]/1024,m["percpu"]/1024,m["sock"]/1024,(m["anon"]+m["kernel"]+m["sock"])/1024}' "$cg/memory.stat"
}
details() {
    local pid exe=
    while read -r pid; do
        exe=$(readlink "/proc/$pid/exe") || continue
        [[ $exe == "$copies/notes."* ]] && break
    done < "$cg/cgroup.procs"
    [[ $exe == "$copies/notes."* ]] || return 0
    grep -E '^(VmPTE|VmData|VmStk):' "/proc/$pid/status"
    for fd in "/proc/$pid/fd/"*; do readlink "$fd"; done
    awk '
        function mapping() {
            if (rss) printf "  %-48s Rss=%3dK Anonymous=%3dK Private_Dirty=%3dK\n", p,rss,anon,dirty
        }
        /^[0-9a-f]+-[0-9a-f]+/ {
            mapping(); rss=anon=dirty=0; p=$1 " " $2
            if ($6 != "") {name=$6; sub(/^.*\//, "", name); p=p " " name}
        }
        /^Rss:/ {rss=$2}
        /^Anonymous:/ {anon=$2}
        /^Private_Dirty:/ {dirty=$2}
        END {mapping()}
    ' "/proc/$pid/smaps"
}

echo "== notes x$n"
st before-traffic
if [[ ${MOTE_DENSITY_DETAILS:-0} == 1 && ${MOTE_DENSITY_TIMELINE:-0} == 1 ]]; then details; fi
ok=0
for i in $(seq "$n"); do
    for r in api/notes assets/app-1a2b3c4d.js; do
        if curl -sf --max-time 2 -o /dev/null "http://127.0.0.1:$((p0+i))/$r"; then ok=$((ok+1)); fi
    done
done
st just-after
sleep "${MOTE_DENSITY_IDLE_SECONDS:-10}"
procs=$(wc -l < "$cg/cgroup.procs")
echo "  ok=$ok/$((2*n)) procs=$procs"
st idle
if [[ ${MOTE_DENSITY_DETAILS:-0} == 1 && $procs -gt 1 ]]; then
    details
fi
(( ok == 2*n && procs == n+1 ))
