#!/bin/bash
# density.sh [copies] [port0]: N distinct binaries in one cgroup; memory after traffic and 10 s idle
cd "$(dirname "$0")/.."; DB="${MOTE_DB:-lab}"; URL="postgres://postgres:lab@127.0.0.1:55432/$DB"
cd bench/out; b=notes; n=${1:-40}; p0=${2:-9500}; mode=; mkdir -p copies; u=mote-$-$n
for i in $(seq $n); do [ -f copies/$b.$i ] || cp $b copies/$b.$i; done

  { echo "cd $PWD; export APP_DATABASE_URL=$URL"; for i in $(seq $n); do echo "APP_LISTEN=127.0.0.1:$((p0+i)) copies/$b.$i >/dev/null 2>&1 &"; done; echo 'exec sleep 1000'; } > copies/$u.sh
  systemd-run --user --quiet --unit $u --collect --working-directory=$PWD bash copies/$u.sh
sleep 2; systemctl --user is-active -q $u || { echo "$u did not start"; exit 1; }; cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value $u); ok=0
st(){ awk -v t="$1" '{m[$1]=$2}END{printf "  %-18s anon=%dK kernel=%dK (stack=%dK pt=%dK slab=%dK percpu=%dK) sock=%dK => unreclaimable %dK\n",t,m["anon"]/1024,m["kernel"]/1024,m["kernel_stack"]/1024,m["pagetables"]/1024,m["slab"]/1024,m["percpu"]/1024,m["sock"]/1024,(m["anon"]+m["kernel"]+m["sock"])/1024}' $cg/memory.stat; }
echo "== $b x$n $mode"; st before-traffic
for i in $(seq $n); do for r in api/notes assets/app-1a2b3c4d.js; do curl -sf -o /dev/null localhost:$((p0+i))/$r && ok=$((ok+1)); done; done
st just-after; sleep 10; echo "  ok=$ok/$((2*n)) procs=$(wc -l <$cg/cgroup.procs)"; st idle
systemctl --user stop $u
rm -rf copies
