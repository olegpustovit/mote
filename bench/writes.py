#!/usr/bin/env python3
"""One write sample of a comparison app. Alternate apps across invocations."""
import argparse
import signal
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

from scoreboard import (APPS, DB_POOL, SCRATCH, database, driver, elapsed, emit, finish, initialize, lock,
                        pg_cpu, pinned_pg, scope_cpu, server, stop_run, system, timeout_run, tree)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apps", nargs="*", choices=APPS, default=None)
    parser.add_argument("--port-base", type=int, default=9873)
    parser.add_argument("--other-cpus", type=float, default=3)
    args = parser.parse_args()
    apps = args.apps or ["mote", "tokio-glibc"]
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)

    SCRATCH.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="writes-", dir=SCRATCH) as temp:
        output = Path(temp)
        initialize(dict.fromkeys(apps), output)
        for app in apps:
            with lock():
                signal.setitimer(signal.ITIMER_REAL, 42)
                try:
                    with pinned_pg() as pg, server(app, 1, output, args.port_base) as (port, pid, cgroup):
                        database("TRUNCATE notes; CHECKPOINT")
                        first, a0, p0 = system(), scope_cpu(cgroup), pg_cpu(tree(pg))
                        with driver(port, "POST:/api/notes", SimpleNamespace(seconds=3, connections=128)) as loadgen:
                            try:
                                time.sleep(1.2)
                                waits = database("""SELECT coalesce(wait_event_type || '/' || wait_event,state), count(*)
                                    FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()
                                    GROUP BY 1 ORDER BY 2 DESC""").splitlines()
                                result = finish(loadgen, 5)
                            finally:
                                if loadgen.poll() is None:
                                    loadgen.kill()
                        pg_pids = tree(pg)
                        load = elapsed(first, system(), omit=[pid, *pg_pids, loadgen.pid],
                                       app=scope_cpu(cgroup)-a0, pg=pg_cpu(pg_pids)-p0,
                                       generator=result["generator_cpus"]*3.2)
                        emit({"app": app, "pool_total": DB_POOL, **result, **load, "pg_waits": waits,
                              "disturbed": load["other_cpus"] > args.other_cpus})
                finally:
                    signal.setitimer(signal.ITIMER_REAL, 0)


if __name__ == "__main__":
    main()
