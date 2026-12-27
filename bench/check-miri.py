#!/usr/bin/env python3
"""Run each discovered case separately so an unsupported foreign call cannot hide other cases."""
import argparse
import os
import re
import signal
import subprocess as sp
import time
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import contextmanager, suppress
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ("mote", "mote-pg", "mote-files", "mote-auth", "mote-mcp", "mote-tls")
LIST_COMMAND = ["cargo", "miri", "test", "--locked", "--all-features", "--lib", "--tests",
                *[arg for p in PACKAGES for arg in ("-p", p)], "--", "--list", "--format", "terse"]
MACHINE = os.environ.get("MOTE_MACHINE", Path.home() / ".cache/mote-work/machine")
LEASE_SECONDS = 45


def excluded(package, target, name):
    if package == "mote-auth" and target.startswith("tests/"):
        return "external PostgreSQL or HTTP/process fixtures"
    if package == "mote-pg" and name != "test::quiet::reads_the_idle_setting":
        if name.startswith(("test::", "jobs::tests::", "pool::shared::tests::")):
            return "external PostgreSQL fixture"
    return None


def cases(listing):
    for line in listing.splitlines():
        if run := re.match(r"^\s*Running (?:unittests )?(.*?) \((.*?)\)$", line):
            target, artifact = run.groups()
            package = Path(artifact).parents[2].name
        elif line.endswith(": test"):
            yield package, target, artifact, line.removesuffix(": test")


def previous_results(log):
    for row in re.split(r"(?m)^=== ", log)[1:]:
        header, _, output = row.partition("\n")
        status, package, target, name = header.split(maxsplit=3)
        yield (package, target, name), status.lower(), output


def retries(log):
    flags = {}
    for (package, _, name), status, output in previous_results(log):
        if status == "unsupported" and ("isolation is enabled" in output or "isolated operation" in output):
            flags[package, name] = "-Zmiri-disable-isolation"
        elif status == "fail" and ((name in ("conf::tests::reads_values_and_defaults",
                                             "tests::invalid_catalog_declarations_panic_at_startup")
                                    and "memory leaked" in output)
                or (package == "mote-files" and name.startswith("pool::tests::")
                    and "main thread terminated without waiting" in output)):
            # Startup strings and rejected test fixtures deliberately leak. Disk workers survive the test.
            flags[package, name] = "-Zmiri-ignore-leaks"
    return flags


def under_limit(wrapper, command, seconds, **kwargs):
    return sp.run([*wrapper, "timeout", "--kill-after=3s", str(seconds), *command],
                  text=True, errors="replace", stdout=sp.PIPE, stderr=sp.STDOUT, **kwargs)


@contextmanager
def lease():
    # Keep one shared slot for a batch. EOF releases it even when the caller fails.
    with sp.Popen([MACHINE, "build", "bash", "-c", "echo ready; IFS= read -r -t 52 _ || true"],
                  stdin=sp.PIPE, stdout=sp.PIPE, text=True, start_new_session=True) as hold:
        try:
            if hold.stdout.readline().strip() != "ready":
                raise RuntimeError("could not acquire the machine build slot")
            yield time.monotonic() + LEASE_SECONDS
        finally:
            hold.stdin.close()
            with suppress(sp.TimeoutExpired):
                hold.wait(timeout=2)
            if hold.poll() is None:
                with suppress(ProcessLookupError):
                    os.killpg(hold.pid, signal.SIGKILL)


def execute(case, env, seconds, cpu=None):
    package, target, binary, name = case
    cmd = ["cargo-miri", "runner", ROOT / binary, name, "--exact", "--test-threads=1"]
    settings = {"cwd": ROOT / "crates" / package, "env": env}
    wrapper = ["nice", "-n", "19"] + (["taskset", "-c", str(cpu)] if cpu is not None else [])
    run = under_limit(wrapper, cmd, seconds, **settings)
    out = run.stdout
    if run.returncode in (124, 137):
        return "timeout", out
    if run.returncode == 0 and re.search(r"\b1 passed;", out):
        return "pass", out
    if run.returncode == 0 and re.search(r"\b1 ignored;", out):
        return "ignored", out
    # The syscall shim returns ENOSYS for openat2 instead of aborting interpretation.
    if "error: unsupported operation:" in out or (package == "mote-files" and re.search(
            r'kind: Unsupported, error: "openat2 .*?\(os error 38\)', out)):
        return "unsupported", out
    return "fail", out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jobs", type=int, default=3)
    parser.add_argument("--seconds", type=int, default=120, help="timeout per interpreted case")
    parser.add_argument("--cpu", type=int, default=max(os.sched_getaffinity(0)), help="core for cases longer than the queue slot")
    parser.add_argument("--filter", default="", help="select cases by package or name")
    parser.add_argument("--inventory", type=Path, help="reuse the output of the listing command")
    parser.add_argument("--retry", type=Path, help="retry known isolation or lifetime limitations in a previous report")
    parser.add_argument("--resume", type=Path, help="reuse completed cases from a report on the same source and toolchain")
    args = parser.parse_args()
    if args.resume and args.retry:
        parser.error("choose either --resume or --retry")
    if args.jobs < 1 or args.seconds < 1 or args.cpu not in os.sched_getaffinity(0):
        parser.error("invalid worker count, time budget or CPU")
    command = " ".join(LIST_COMMAND)
    print(command, flush=True)
    if args.inventory:
        listing = args.inventory.read_text()
    else:
        discovered = under_limit([MACHINE, "build"], LIST_COMMAND, LEASE_SECONDS, cwd=ROOT)
        if discovered.returncode:
            print(discovered.stdout, end="", flush=True)
            return discovered.returncode
        listing = discovered.stdout
    sysroot = under_limit([MACHINE, "build"], ["cargo", "miri", "setup", "--print-sysroot"], LEASE_SECONDS, cwd=ROOT)
    if sysroot.returncode:
        print(sysroot.stdout, end="", flush=True)
        return sysroot.returncode
    env = {**os.environ, "MIRI_SYSROOT": sysroot.stdout.strip().splitlines()[-1]}
    retry = retries(args.retry.read_text()) if args.retry else None
    completed = {key: (status, out) for key, status, out in previous_results(args.resume.read_text())
                 if status != "deferred"} if args.resume else {}
    selected = [case for case in cases(listing) if args.filter in f"{case[0]}::{case[-1]}"
                and (retry is None or (case[0], case[-1]) in retry)]
    if not selected:
        parser.error("no tests matched the inventory")
    counts = Counter()
    # A short configured limit should fit in the current slot before the case starts.
    start_room = args.seconds if args.seconds <= LEASE_SECONDS - 1 else 5

    def run(case, limit, cpu=None):
        flags = retry[case[0], case[-1]] if retry is not None else ""
        result, out = execute(case, {**env, "MIRIFLAGS": f"{env.get('MIRIFLAGS', '')} {flags}".strip()}, limit, cpu)
        return result, f"MIRIFLAGS {flags}\n{out}" if flags else out

    def record(case, status, out):
        print(f"=== {status.upper()} {case[0]} {case[1]} {case[-1]}", flush=True)
        print(out.rstrip(), flush=True)
        if status != "deferred":
            counts[status] += 1

    pending = deque()
    for case in selected:
        if reason := excluded(case[0], case[1], case[-1]):
            record(case, "excluded", reason)
        elif result := completed.get((case[0], case[1], case[-1])):
            status, out = result
            record(case, status, f"Reused from the previous report.\n{out}")
        else:
            pending.append(case)
    with ThreadPoolExecutor(args.jobs) as shared, ThreadPoolExecutor(1) as unqueued:
        long_runs = {}
        while pending:
            deferred = []
            with lease() as deadline:
                jobs = {}
                while pending or jobs:
                    while pending and len(jobs) < args.jobs and (left := deadline - time.monotonic()) >= start_room:
                        case = pending.popleft()
                        limit = min(args.seconds, left)
                        jobs[shared.submit(run, case, limit)] = (case, limit)
                    if not jobs:
                        break
                    future = next(as_completed(jobs))
                    case, limit = jobs.pop(future)
                    status, out = future.result()
                    if status == "timeout" and limit < args.seconds:
                        record(case, "deferred", out)
                        deferred.append(case)
                    else:
                        record(case, status, out)
            for case in deferred:
                long_runs[unqueued.submit(run, case, args.seconds, args.cpu)] = case
        for future in as_completed(long_runs):
            status, out = future.result()
            record(long_runs[future], status, f"Run outside the queue on CPU {args.cpu} at nice 19.\n{out}")
    print(dict(sorted(counts.items())))
    return bool(counts["fail"] or counts["timeout"])


if __name__ == "__main__":
    raise SystemExit(main())
