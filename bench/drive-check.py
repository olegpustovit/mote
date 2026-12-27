#!/usr/bin/env python3
"""Compare three load executables against the same /healthz server."""
import argparse
import json
import os
import signal
import statistics
import subprocess as sp
import tempfile
import time
from collections import defaultdict
from pathlib import Path

from scoreboard import (SCRATCH, elapsed, emit, lock, scope_cpu, server, stop_run,
                        system, timeout_run)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="directory containing the release binary named mote")
    parser.add_argument("old_next", type=Path)
    parser.add_argument("old_scoreboard", type=Path)
    parser.add_argument("shared", type=Path)
    parser.add_argument("--port-base", type=int, default=9690)
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)
    drivers = {key: getattr(args, key).resolve() for key in ("old_next", "old_scoreboard", "shared")}
    for binary in drivers.values():
        if not binary.is_file():
            parser.error("every generator must be built before measurement")
    SCRATCH.mkdir(exist_ok=True)
    data = defaultdict(list)
    with lock(), tempfile.TemporaryFile(dir=SCRATCH) as requests:
        signal.setitimer(signal.ITIMER_REAL, 45)
        try:
            with server("mote", 1, args.server.resolve(), args.port_base, stderr=requests) as (port, pid, cgroup):
                # Exclude the readiness probe and include the generator's warmup in the request count.
                time.sleep(.05)
                for order in (["old_next", "shared", "old_scoreboard"],
                              ["old_scoreboard", "shared", "old_next"],
                              ["old_next", "old_scoreboard", "shared"]):
                    for name in order:
                        start = requests.tell()
                        before, cpu0 = system(), scope_cpu(cgroup)
                        proc = sp.run(["perf", "stat", "--no-big-num", "-x", ";", "-e", "instructions:u",
                                       "-p", str(pid), "--", "sh", "-c", '"$@" && sleep .03', "sh",
                                       "taskset", "-c", "8-15", drivers[name], f"127.0.0.1:{port}",
                                       "drive", "/healthz", "128", "1", "4", "40000"],
                                      text=True, capture_output=True, timeout=5, env={**os.environ, "LC_ALL": "C"})
                        after = system()
                        proc.check_returncode()
                        load = json.loads(proc.stdout)
                        counts = [line.split(";") for line in proc.stderr.splitlines() if "instructions" in line]
                        instructions = sum(int(fields[0]) for fields in counts if fields[0].isdigit())
                        logged = [json.loads(line) for line in os.pread(requests.fileno(), requests.tell()-start, start).splitlines()]
                        served = sum(row.get("msg") == "request" and row.get("path") == "/healthz" and row.get("status") == 200
                                     for row in logged)
                        if not instructions or not served or load["errors"] or any(row.get("msg") == "log lines dropped" for row in logged):
                            raise RuntimeError(f"incomplete instructions or request count for {name}")
                        ratio = instructions / served
                        data[name].append(ratio)
                        activity = elapsed(before, after, omit=(pid,), app=scope_cpu(cgroup)-cpu0,
                                           generator=load["generator_cpus"]*1.2)
                        emit({"driver": name, **load, **activity, "disturbed": activity["other_cpus"] > 3,
                              "perf": proc.stderr.splitlines(), "requests_including_warmup": served,
                              "instructions_per_request": round(ratio, 2)})
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
    medians = {name: statistics.median(values) for name, values in data.items()}
    relative = {name: (medians["shared"] / median - 1) * 100 for name, median in medians.items() if name != "shared"}
    emit({"instructions_per_request_medians": medians, "shared_difference_pct": relative})
    return any(abs(change) > 2 for change in relative.values())


if __name__ == "__main__":
    raise SystemExit(main())
