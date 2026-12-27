#!/usr/bin/env python3
"""Compare Tokio list buffering and request logging by server instructions."""
import argparse
import json
import os
import signal
import statistics
import subprocess as sp
from collections import defaultdict
from pathlib import Path

from scoreboard import (COMPARE, SEED, command, database, emit, lock, request,
                        server, stop_run, timeout_run)


def sample(output, port_base, stack, path, rate, env):
    driver = COMPARE / "load/target/release/load"
    with lock("build"):
        signal.setitimer(signal.ITIMER_REAL, 40)
        try:
            with server(stack, 1, output, port_base, settings=env) as (port, pid, _):
                if path == "/api/notes":
                    database(SEED)
                    request(port, path)
                load = ["taskset", "-c", "8-15", driver, f"127.0.0.1:{port}", "drive", path, "128", "1", "4", str(rate)]
                # The driver reports completions in warm-up as well as the timed window.
                # Leave perf attached briefly so outstanding server work is counted.
                sp.run(load, check=True, capture_output=True, timeout=5)
                proc = sp.run(["perf", "stat", "--no-big-num", "-x", ";", "-e", "instructions:u", "-p", str(pid), "--",
                            "sh", "-c", '"$@" && sleep .03', "sh", *load],
                           check=True, text=True, capture_output=True, timeout=5, env={**os.environ, "LC_ALL": "C"})
                result = json.loads(proc.stdout)
                counts = [line.split(";") for line in proc.stderr.splitlines() if "instructions" in line]
                instructions = sum(int(fields[0]) for fields in counts if fields[0].isdigit())
                result.update(perf=proc.stderr.splitlines(), instructions=instructions)
                if instructions and result["responses_total"] and not result["errors_total"] and result["rps"] >= .99 * rate:
                    result["instructions_per_request"] = round(instructions / result["responses_total"], 2)
                return result
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", type=Path, help="directory containing mote and tokio-glibc release binaries")
    parser.add_argument("--port-base", type=int, default=9690)
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)
    cases = {
        "collect": ("tokio-glibc", "/api/notes", 5000, {"APP_LIST_FETCH": "collect"}),
        "stream": ("tokio-glibc", "/api/notes", 5000, {"APP_LIST_FETCH": "stream"}),
        "tokio-log": ("tokio-glibc", "/healthz", 40000, {}),
        "tokio-no-log": ("tokio-glibc", "/healthz", 40000, {"APP_REQUEST_LOG": "off"}),
        "mote-log": ("mote", "/healthz", 40000, {}),
    }
    samples = defaultdict(list)
    emit({"type": "config", "commit": command(["git", "rev-parse", "HEAD"]).strip(), "lock": "build"})
    for round_no in range(1, 4):
        order = list(cases)
        for variant in (order if round_no % 2 else order[::-1]):
            result = sample(args.binaries, args.port_base, *cases[variant])
            emit({"type": "run", "round": round_no, "variant": variant, **result})
            if "instructions_per_request" in result:
                samples[variant].append(result["instructions_per_request"])
    emit({"type": "end", "instructions_per_request": {variant: {"n": len(data), "median": statistics.median(data),
          "range": [min(data), max(data)]} for variant, data in samples.items()}})
    return any(len(samples[variant]) != 3 for variant in cases)


if __name__ == "__main__":
    raise SystemExit(main())
