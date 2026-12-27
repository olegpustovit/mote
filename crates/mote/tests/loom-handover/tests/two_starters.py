"""Every order of steps of http_loops.rs at fed79cd when two loops begin a turn while loop 0 ends one between two scans.

Loops 1 and 2 run begin_turn and wake_monitor, loop 0 the part of before_wait without a scan. Each access is one step and
all loops see the same order, as with SeqCst. Bad is an end in which loop 0 waits without a limit, nobody woke it, and both
others work. Prints the shortest such order: loop 1, in its last look, stores loop 2 as the monitor for a moment, over the
request for one, and loop 0 reads that. It takes a loop 2 that ends a turn and begins another between two reads of loop 1.
Run it with python3; it needs nothing else.
"""
from collections import deque
NEED = 8

def starter(me, clean):
    """A generator of steps: it yields (name, function of the shared state) and gets the result."""
    yield "turn[%d] = 1" % me, lambda s: s.__setitem__("t%d" % me, 1)
    m = yield "reads monitor", lambda s: s["mon"]
    if m != me:
        if not (yield "reads needed", lambda s: s["need"]): return
        def take(s): old = s["need"]; s["need"] = 0; return old
        if not (yield "takes needed", take): return
    looks = 0
    while True:
        stored = False
        for i in range(3):
            if i == me: continue
            if (yield "reads turn[%d]" % i, lambda s: s["t%d" % i]): continue
            yield "monitor = %d" % i, lambda s: s.__setitem__("mon", i)
            stored = True
            if not (yield "reads turn[%d] again" % i, lambda s: s["t%d" % i]):
                yield "wakes %d" % i, lambda s: s.__setitem__("w%d" % i, 1)
                return
        yield "monitor = NEED", lambda s: s.__setitem__("mon", NEED)
        yield "needed = 1", lambda s: s.__setitem__("need", 1)
        looks += 1
        if looks >= 2 and not (clean and stored): return

def again(me, clean):
    """Loop me ends the turn it is in, also between two scans, and at once begins another."""
    yield "turn[%d] = 0" % me, lambda s: s.__setitem__("t%d" % me, 0)
    def adopt(s):
        if s["mon"] == NEED: s["mon"] = me
    if (yield "reads monitor", lambda s: s["mon"]) == NEED: yield "takes the watch", adopt
    yield from starter(me, clean)

def ender():
    yield "turn[0] = 0", lambda s: s.__setitem__("t0", 0)
    m = yield "reads monitor", lambda s: s["mon"]
    def adopt(s):
        if s["mon"] == NEED: s["mon"] = 0
    if m == NEED: yield "takes the watch", adopt
    if m in (0, NEED): yield "waits a short time", lambda s: s.__setitem__("short", 1)

def replay(order, clean, monitor, twice):
    s = dict(t0=1, t1=0, t2=int(twice), mon=monitor, need=1, w0=0, w1=0, w2=0, short=0)
    threads = [ender(), starter(1, clean), again(2, clean) if twice else starter(2, clean)]
    pending, log = [next(t) for t in threads], []
    local = [(), (), ()]
    for who in order:
        name, step = pending[who]
        r = step(s)
        log.append("loop %d %s%s" % (who, name, "" if r is None else " -> %s" % r))
        local[who] += (name, r)
        try: pending[who] = threads[who].send(r)
        except StopIteration: pending[who] = None
    return s, pending, log, tuple(local)

def search(clean, monitor, most, twice):
    seen, queue, n = set(), deque([()]), 0
    while queue:
        order = queue.popleft()
        s, pending, log, local = replay(order, clean, monitor, twice)
        key = (tuple(sorted(s.items())), local)
        if key in seen: continue
        seen.add(key); n += 1
        if n > most: return n, None, False
        live = [i for i in range(3) if pending[i]]
        if not live and not s["short"] and not s["w0"]: return n, log, True
        queue.extend(order + (i,) for i in live)
    return n, None, True

for twice in (False, True):
    for clean in (False, True):
        for monitor in (9, 0, 1, 2, NEED):
            n, bad, whole = search(clean, monitor, 400000, twice)
            print("loop 2 ends a turn first," if twice else "both only begin,", "last look without a store:" if clean else "as it is:",
                  "monitor was", monitor, "-", n, "states,",
                  "BAD:\n    " + "\n    ".join(bad) if bad else "never bad" if whole else "never bad so far, search cut short")
            if bad: break
