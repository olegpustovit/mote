#!/usr/bin/env python3
"""Run each discovered case separately so an unsupported foreign call cannot hide other cases."""
import argparse
import os
import re
import subprocess as sp
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Lock

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ("mote", "mote-pg", "mote-files", "mote-auth", "mote-mcp", "mote-tls")
LIST_COMMAND = ["cargo", "miri", "test", "--locked", "--all-features", "--lib", "--tests",
                *[arg for p in PACKAGES for arg in ("-p", p)], "--", "--list", "--format", "terse"]
MACHINE = os.environ.get("MOTE_MACHINE", Path.home() / ".cache/mote-work/machine")
LEASE_SECONDS = 45
LONG_CASE = Lock()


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


def retries(log):
    flags = {}
    for row in re.split(r"(?m)^=== ", log)[1:]:
        header, _, output = row.partition("\n")
        status, package, _, name = header.split(maxsplit=3)
        if status == "UNSUPPORTED" and ("isolation is enabled" in output or "isolated operation" in output):
            flags[package, name] = "-Zmiri-disable-isolation"
        elif status == "FAIL" and ((name == "conf::tests::reads_values_and_defaults" and "memory leaked" in output)
                or (package == "mote-files" and name.startswith("pool::tests::")
                    and "main thread terminated without waiting" in output)):
            # Startup values deliberately have process lifetime. Disk pools retire detached workers after quiet.
            flags[package, name] = "-Zmiri-ignore-leaks"
    return flags


def under_limit(wrapper, command, seconds, **kwargs):
    return sp.run([*wrapper, "timeout", "--kill-after=3s", str(seconds), *command],
                  text=True, errors="replace", stdout=sp.PIPE, stderr=sp.STDOUT, **kwargs)


def execute(case, env, seconds, cpu):
    package, target, binary, name = case
    if reason := excluded(package, target, name):
        return "excluded", reason
    cmd = ["cargo-miri", "runner", ROOT / binary, name, "--exact", "--test-threads=1"]
    settings = {"cwd": ROOT / "crates" / package, "env": env}
    run = under_limit([MACHINE, "build"], cmd, min(seconds, LEASE_SECONDS), **settings)
    out = run.stdout
    if run.returncode in (124, 137) and seconds > LEASE_SECONDS:
        with LONG_CASE:
            run = under_limit(["nice", "-n", "19", "taskset", "-c", str(cpu)], cmd, seconds, **settings)
        out += f"\nRetried outside the queue on CPU {cpu} at nice 19.\n" + run.stdout
    if run.returncode in (124, 137):
        return "timeout", out
    if run.returncode == 0 and re.search(r"\b1 passed;", out):
        return "pass", out
    if run.returncode == 0 and re.search(r"\b1 ignored;", out):
        return "ignored", out
    if "error: unsupported operation:" in out:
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
    args = parser.parse_args()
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
    env = {**os.environ, "MIRI_SYSROOT": sp.check_output(["cargo", "miri", "setup", "--print-sysroot"],
                                                        cwd=ROOT, text=True).strip()}
    retry = retries(args.retry.read_text()) if args.retry else None
    selected = [case for case in cases(listing) if args.filter in f"{case[0]}::{case[-1]}"
                and (retry is None or (case[0], case[-1]) in retry)]
    if not selected:
        parser.error("no tests matched the inventory")
    counts = Counter()

    def run(case):
        flags = retry[case[0], case[-1]] if retry is not None else ""
        result, out = execute(case, {**env, "MIRIFLAGS": f"{env.get('MIRIFLAGS', '')} {flags}".strip()}, args.seconds, args.cpu)
        return result, f"MIRIFLAGS {flags}\n{out}" if flags else out

    with ThreadPoolExecutor(args.jobs) as executor:
        for case, (status, out) in zip(selected, executor.map(run, selected), strict=True):
            print(f"=== {status.upper()} {case[0]} {case[1]} {case[-1]}", flush=True)
            print(out.rstrip(), flush=True)
            counts[status] += 1
    print(dict(sorted(counts.items())))
    return bool(counts["fail"] or counts["timeout"])


if __name__ == "__main__":
    raise SystemExit(main())
