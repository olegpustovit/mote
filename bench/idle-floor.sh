#!/bin/bash
# Estimate process and descriptor costs by adding one resource at a time.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -m) != x86_64 ]]; then echo 'This probe uses the x86-64 Linux syscall ABI.' >&2; exit 2; fi
mkdir -p target
work=$(mktemp -d "$PWD/target/idle-floor.XXXXXX")
unit=
trap 'if [[ -n "$unit" ]]; then systemctl --user stop "$unit" || true; fi; rm -rf "$work"' EXIT
cat > "$work/floor.c" <<'C'
/* No CRT, libc, allocator or userspace work after startup. */
static long k(long n, long a, long b, long c, long d) {
    register long r10 __asm__("r10") = d;
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10) : "rcx", "r11", "memory");
    if (r < 0 && n != 34) __asm__ volatile("syscall" : : "a"(60L), "D"(1L) : "rcx", "r11", "memory");
    return r;
}
void _start(void) {
#if MODE >= 1
    long e = k(291,0,0,0,0); /* epoll_create1 */
#endif
#if MODE >= 2
    long w = k(290,0,0,0,0); /* eventfd2 */
#endif
#if MODE >= 3
    struct __attribute__((packed)) { unsigned events; unsigned long data; } v = {1, 0};
    k(233,e,1,w,(long)&v); /* epoll_ctl */
#endif
#if MODE >= 4
    unsigned long mask = 1UL << 14;
    k(14,0,(long)&mask,0,8); /* rt_sigprocmask */
    long s = k(289,-1,(long)&mask,8,0); /* signalfd4 */
    k(233,e,1,s,(long)&v);
#endif
#if MODE >= 5
    char addr[16] = {2,0,0,0,127,0,0,1};
    long l = k(41,2,1,0,0); /* socket */
    k(49,l,(long)addr,16,0); /* bind to an ephemeral port */
    k(50,l,128,0,0); /* listen */
    k(233,e,1,l,(long)&v);
#endif
    for (;;) k(34,0,0,0,0); /* pause */
}
C
n=${1:-40}
for mode in empty 0 1 2 3 4 5; do
    unit=mote-floor-$BASHPID-$mode
    {
        if [[ $mode != empty ]]; then
            cc -nostdlib -static -fno-stack-protector -Os -DMODE="$mode" -o "$work/floor" "$work/floor.c"
            for i in $(seq "$n"); do printf '%q >/dev/null 2>&1 &\n' "$work/floor"; done
        fi
        echo 'exec sleep 1000'
    } > "$work/run.sh"
    systemd-run --user --quiet --unit "$unit" --collect --property KillSignal=SIGINT --property TimeoutStopSec=1s bash "$work/run.sh"
    sleep 1
    cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value "$unit")
    count=$(wc -l < "$cg/cgroup.procs")
    echo "$mode procs=$count"
    awk '/^(anon|kernel|kernel_stack|pagetables|percpu|slab|sock) / {printf "%s=%.2fKiB ",$1,$2/1024}END{print ""}' "$cg/memory.stat"
    if [[ $mode != empty ]]; then
        (( count == n + 1 ))
        pid=$(awk 'NR == 2 { print }' "$cg/cgroup.procs")
        grep -E '^(VmPTE|VmData|VmStk):' "/proc/$pid/status"
    fi
    systemctl --user stop "$unit"
    unit=
done
