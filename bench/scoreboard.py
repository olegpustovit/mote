#!/usr/bin/env python3
"""Run the comparison on the 24-CPU mote development host. See compare/README.md."""
import argparse
import contextlib
import fcntl
import http.client
import json
import os
import random
import resource
import shutil
import signal
import socket
import statistics
import subprocess as sp
import tempfile
import time
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPARE = ROOT / "bench/compare"
SCRATCH = COMPARE / "target"
MACHINE = Path.home() / ".cache/mote-work"
HZ = os.sysconf("SC_CLK_TCK")
PG_HOST = "127.0.0.1"
PG_PORT = "55432"
PG_CONTAINER = "leanlab-pg"
DB = os.getenv("MOTE_DB", "lane_scoreboard")
PG_CPUS = set(range(16, 24))
APP_CPUS = {1: "0-1", 4: "0-7"}
GEN_CPUS = "8-15"
APPS = ("mote", "tokio-glibc", "tokio-mimalloc")
PATHS = {
    "health": "/healthz", "static": "/assets/app.js", "read": "/api/notes/n5",
    "list": "/api/notes", "write": "POST:/api/notes",
}
SEED = """TRUNCATE notes;
INSERT INTO notes (id, title, body, created_at)
SELECT 'n'||i, 'note '||i, repeat('x', 64), '2026-01-01'::timestamptz + i * interval '1 second'
FROM generate_series(1,256) i"""


def command(args, *, timeout=10, **kwargs):
    with sp.Popen(args, text=True, stdout=sp.PIPE, stderr=sp.PIPE, start_new_session=True, **kwargs) as child:
        try:
            stdout, stderr = child.communicate(timeout=timeout)
        except BaseException:
            # A waiting machine wrapper can have a flock child holding the gate.
            with contextlib.suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGKILL)
            child.communicate()
            raise
        if child.returncode:
            raise sp.CalledProcessError(child.returncode, args, stdout, stderr)
        return stdout


def emit(row):
    print(json.dumps(row, sort_keys=True), flush=True)


def database(sql, database=DB):
    return command(["podman", "exec", "-e", "PGPASSWORD=lab", PG_CONTAINER, "psql", "-qAtX",
                    "-v", "ON_ERROR_STOP=1", "-h", PG_HOST, "-p", PG_PORT, "-U", "postgres",
                    "-d", database, "-c", sql], timeout=4)


def read(path):
    return Path(path).read_text()


def proc_stat(pid):
    name, fields = read(f"/proc/{pid}/stat").rsplit(")", 1)
    fields = fields.split()
    return (int(fields[11]) + int(fields[12]), int(fields[19]), name.partition(" (")[2])


def system():
    cpu = {}
    for line in read("/proc/stat").splitlines():
        name, *counts = line.split()
        if not name.startswith("cpu"):
            break
        t = list(map(int, counts))
        cpu[name] = sum(t[:3] + t[5:8])
    tasks = {}
    for entry in Path("/proc").iterdir():
        if entry.name.isdecimal():
            try:
                tasks[int(entry.name)] = proc_stat(entry.name)
            except OSError:
                pass
    return time.monotonic(), read("/proc/loadavg").split()[:3], cpu, tasks


def elapsed(before, after, *, omit=(), app=0, pg=0, generator=0):
    t0, load0, cpu0, tasks0 = before
    t1, load1, cpu1, tasks1 = after
    interval = t1 - t0
    busy = (cpu1["cpu"] - cpu0["cpu"]) / HZ
    grouped = {"app": range(8), "load": range(8, 16), "db": range(16, 24)}
    regions = {key: round(sum(cpu1[f"cpu{n}"] - cpu0[f"cpu{n}"] for n in ids) / HZ / interval, 3)
               for key, ids in grouped.items()}
    busiest = []
    for pid, (ticks, start, name) in tasks1.items():
        if pid in omit:
            continue
        old_ticks, old_start, _ = tasks0.get(pid, (0, start, name))
        if old_start == start and ticks > old_ticks:
            busiest.append(((ticks - old_ticks) / HZ / interval, pid, name))
    return {"measured_seconds": round(interval, 4), "load_before": load0, "load_after": load1,
            "busy_cpus": regions, "other_cpus": round(max(0, busy-app-pg-generator)/interval, 3),
            "other_processes": [{"pid": pid, "comm": name, "cpus": round(cpus, 3)}
                                for cpus, pid, name in sorted(busiest, reverse=True)[:8]]}


def tree(parent):
    result = [parent]
    for pid in result:
        try:
            result.extend(map(int, read(f"/proc/{pid}/task/{pid}/children").split()))
        except FileNotFoundError:
            pass
    return result


def pg_cpu(pids):
    total = 0
    for pid in pids:
        try:
            total += proc_stat(pid)[0]
        except FileNotFoundError:
            pass
    return total / HZ


def affinity(mapping):
    code = "import json,os,sys; p=json.loads(sys.argv[1]); " + "\nfor pid, cpus in p.items():\n try: os.sched_setaffinity(int(pid), cpus)\n except ProcessLookupError: pass"
    command(["podman", "unshare", "python3", "-c", code, json.dumps(mapping)], timeout=4)


@contextlib.contextmanager
def pinned_pg():
    pid = int(command(["podman", "inspect", PG_CONTAINER, "--format", "{{.State.Pid}}"], timeout=4))
    old = {p: sorted(os.sched_getaffinity(p)) for p in tree(pid) if Path(f"/proc/{p}").exists()}
    try:
        affinity({p: sorted(PG_CPUS) for p in old})
        yield pid
    finally:
        affinity({p: old.get(p, old[pid]) for p in tree(pid)})


@contextlib.contextmanager
def lock(exclusive):
    if exclusive:
        # The wrapper owns the gate and lock. EOF releases its lease early.
        lease = sp.Popen([MACHINE / "machine", "measure", "bash", "-c",
                         "echo locked; IFS= read -r -t 55 _ || true"],
                        stdin=sp.PIPE, stdout=sp.PIPE, text=True, start_new_session=True)
        acquired = False
        try:
            acquired = lease.stdout.readline().strip() == "locked"
            if not acquired:
                raise RuntimeError("machine measure did not acquire the lock")
            yield
        finally:
            lease.stdin.close()
            lease.stdout.close()
            if acquired:
                with contextlib.suppress(sp.TimeoutExpired):
                    lease.wait(timeout=2)
            if lease.poll() is None:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(lease.pid, signal.SIGKILL)
                lease.wait(timeout=2)
        return
    with (MACHINE / "machine.lock").open("a") as handle:
        with (MACHINE / "machine.gate").open("a") as gate:
            fcntl.flock(gate, fcntl.LOCK_SH)
            fcntl.flock(handle, fcntl.LOCK_SH)
        yield


def timeout_run(_signum, _frame):
    raise TimeoutError("runtime measurement exceeded its lock budget")


def stop_run(_signum, _frame):
    raise KeyboardInterrupt


def manifest(app, root=ROOT):
    return root / "bench/compare" / ("mote-app" if app == "mote" else "tokio-app") / "Cargo.toml"


def features(app):
    return ["--features", "mimalloc"] if app == "tokio-mimalloc" else []


def binary(app, profile="release", root=ROOT):
    return manifest(app, root).parent / "target" / profile / ("compare-mote" if app == "mote" else "compare-tokio")


def cargo(args, *, timeout=1200, cwd=ROOT, env=None, timed=False):
    wrapper = ["nice", "-n", "19"] if timed else [MACHINE / "machine", "build"]
    return command([*wrapper, "taskset", "-c", "0-7", "cargo", *map(str, args)],
                   cwd=cwd, timeout=timeout, env={**os.environ, "CARGO_BUILD_JOBS": "6", "CARGO_NET_OFFLINE": "true", **(env or {})})


def initialize(apps, output):
    cargo(["build", "--locked", "--release", "--manifest-path", COMPARE / "load/Cargo.toml"])
    for app in apps:
        cargo(["build", "--locked", "--release", f"--manifest-path={manifest(app)}", *features(app)])
        shutil.copy2(binary(app), output / app)


def request(port, path, *, keep=False):
    conn = socket.create_connection(("127.0.0.1", port), timeout=2)
    retained = False
    try:
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        conn.sendall(f"GET {path} HTTP/1.1\r\nHost: local\r\n\r\n".encode())
        reply = http.client.HTTPResponse(conn)
        reply.begin()
        if reply.status != 200:
            raise RuntimeError(f"{path} returned {reply.status}")
        if path == "/api/events":
            if reply.readline() != b": ready\n" or reply.readline() != b"\n":
                raise RuntimeError("SSE handshake incomplete")
        else:
            reply.read()
        if keep:
            retained = True
            return conn, reply
        reply.close()
    finally:
        if not retained:
            conn.close()


@contextlib.contextmanager
def server(app, threads, pool, output):
    port = 9760 + APPS.index(app)
    unit = f"lane-scoreboard-{os.getpid()}-{port}.scope"
    with socket.socket() as probe:
        probe.settimeout(.1)
        if probe.connect_ex(("127.0.0.1", port)) == 0:
            raise RuntimeError(f"benchmark port {port} is already in use")
    env = {**os.environ, "APP_LISTEN": f"127.0.0.1:{port}", "APP_THREADS": str(threads),
           "APP_DB_MAX": str(pool), "APP_DATABASE_URL": f"postgres://postgres:lab@{PG_HOST}:{PG_PORT}/{DB}"}
    child = sp.Popen(["systemd-run", "--user", "--scope", "--quiet", "--collect", f"--unit={unit}",
                      "taskset", "-c", APP_CPUS[threads], output / app], env=env,
                     stdout=sp.DEVNULL, stderr=sp.DEVNULL, start_new_session=True)
    try:
        deadline = time.monotonic() + 4
        while True:
            try:
                request(port, "/healthz")
                break
            except OSError:
                if child.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f"{app} did not listen on {port} (exit={child.poll()})")
                time.sleep(.01)
        cgroup = Path("/sys/fs/cgroup") / read(f"/proc/{child.pid}/cgroup").strip().split(":")[-1].lstrip("/")
        if cgroup.name != unit:
            raise RuntimeError(f"app did not enter {unit}")
        # Keep request log generation enabled. Use the same sink for both without generating disk I/O.
        yield port, child.pid, cgroup
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except sp.TimeoutExpired:
                child.kill()
                child.wait(timeout=2)


def counters(path):
    values = {}
    for line in read(path).splitlines():
        key, value, *_ = line.split()
        if value.isdecimal():
            values[key] = int(value)
    return values


def scope_cpu(cgroup):
    return counters(cgroup / "cpu.stat")["usage_usec"] / 1e6


def memory(pid, cgroup):
    smaps = counters(f"/proc/{pid}/smaps_rollup")
    cg = counters(cgroup / "memory.stat")
    return {"private_kib": smaps["Private_Clean:"] + smaps["Private_Dirty:"], "pss_kib": smaps["Pss:"],
            "scope_kib": (cg["anon"] + cg["kernel"] - cg["slab_reclaimable"]) / 1024}


def sched_slices(pid):
    return {entry.name: int(read(entry / "schedstat").split()[2]) for entry in Path(f"/proc/{pid}/task").iterdir()}


def driver(port, path, args, *, rate=0, secondary=False, mixed=False):
    cpus = "14-15" if secondary else "8-13" if mixed else GEN_CPUS
    conns, threads = (4, 1) if secondary else (args.connections, 4)
    return sp.Popen(["taskset", "-c", cpus, COMPARE / "load/target/release/load", f"127.0.0.1:{port}",
                     "drive", path, str(conns), str(args.seconds), str(threads), str(rate)],
                    stdout=sp.PIPE, stderr=sp.PIPE, text=True)


def finish(child, timeout):
    stdout, stderr = child.communicate(timeout=timeout)
    if child.returncode != 0:
        raise RuntimeError(stderr.strip()[:500])
    return json.loads(stdout)


def drive(port, path, args, *, rate=0, slow=None):
    jobs = []
    try:
        jobs.append(driver(port, PATHS[path], args, rate=rate, mixed=slow is not None))
        if slow:
            jobs.append(driver(port, slow, args, rate=args.slow_rate, secondary=True))
        return [finish(job, args.seconds + 3) for job in jobs], [job.pid for job in jobs]
    finally:
        for job in jobs:
            if job.poll() is None:
                job.kill()
                job.communicate(timeout=2)


def runtime(app, threads, phase, workload, args, output, rate, budget=48):
    signal.setitimer(signal.ITIMER_REAL, budget)
    try:
        with pinned_pg() as pg, server(app, threads, args.pool, output) as (port, pid, cgroup):
            if workload in ("read", "list", "write") or phase == "memory-after":
                database(SEED)
                request(port, "/api/notes/n5")
            if phase in ("memory-start", "wakeups"):
                time.sleep(12)
            pg0 = pg_cpu(tree(pg))
            first = system()
            a0 = scope_cpu(cgroup)
            generator = 0
            gen_pids = []
            if phase in ("throughput", "fixed", "mixed"):
                slow = ("/api/slow" if workload == "inline" else "/api/slow-blocking") if phase == "mixed" else None
                results, gen_pids = drive(port, "health" if slow else workload, args, rate=rate, slow=slow)
                counters_ = results[0]
                generator = sum(r["generator_cpus"] for r in results) * (args.seconds + .2)
                values = {**counters_, "scheduled_rps": rate, "offered_connections": args.connections}
                if slow:
                    values.update(slow_p99_us=results[1]["p99_us"], slow_rps=results[1]["rps"],
                                  errors=values["errors"] + results[1]["errors"])
            elif phase == "memory-after":
                results, gen_pids = drive(port, "list", args)
                generator = results[0]["generator_cpus"] * (args.seconds + .2)
                time.sleep(12)
                values = {**memory(pid, cgroup), "errors": results[0]["errors"]}
            elif phase == "wakeups":
                start = sched_slices(pid)
                time.sleep(10)
                end = sched_slices(pid)
                values = {"wakeups_10s": sum(end[t] - start.get(t, 0) for t in end),
                          "threads_start": len(start), "threads_end": len(end)}
            elif phase in ("waiting", "live"):
                path, count = ("/api/events", 1000) if phase == "live" else ("/healthz", 500)
                with contextlib.ExitStack() as stack:
                    for _ in range(count):
                        conn, reply = request(port, path, keep=True)
                        stack.enter_context(conn)
                        stack.callback(reply.close)
                    values = {**memory(pid, cgroup), "connections": count}
            else:
                values = memory(pid, cgroup)
            a = scope_cpu(cgroup) - a0
            last = system()
            pg_pids = tree(pg)
            pg_used = pg_cpu(pg_pids) - pg0
            activity = elapsed(first, last, omit=[pid, *pg_pids, *gen_pids], app=a, pg=pg_used, generator=generator)
            if phase == "throughput" and values["rps"]:
                values["app_cpu_us_per_request"] = round(a * 1e6 / (values["rps"] * (args.seconds + .2)), 3)
            return {**values, **activity, "app_cpu_seconds": round(a, 6), "pg_cpu_seconds": round(pg_used, 4),
                    "generator_cpu_seconds": round(generator, 4)}
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)


def copy_sources(target):
    def ignore(_dir, names):
        return set(names) & {".git", "target", "__pycache__", "node_modules"}

    for item in ("apps", "crates", ".cargo", "bench/compare", "bench/load", "bench/linker.sh", "Cargo.toml", "Cargo.lock"):
        dest = target / item
        dest.parent.mkdir(parents=True, exist_ok=True)
        src = ROOT / item
        if src.is_dir():
            shutil.copytree(src, dest, ignore=ignore)
        else:
            shutil.copy2(src, dest)


def builds(app, args, report):
    # Cargo runs under the shared build lock. A cold optimized build can exceed one minute.
    with tempfile.TemporaryDirectory(prefix="scoreboard-build-", dir=SCRATCH) as temp:
        source = Path(temp)
        copy_sources(source)
        manifest_arg = f"--manifest-path={manifest(app, source)}"
        base = ["--locked", manifest_arg, *features(app)]
        test = ["t", manifest_arg, "--test", "same", *features(app)]
        env = {"MOTE_DB": DB, "COMPARE_TEST_PORT": str(9780 + APPS.index(app))}

        def timed(name, run):
            with lock(False):
                first = system()
                started = time.monotonic()
                cpu0 = resource.getrusage(resource.RUSAGE_CHILDREN)
                result = run()
                cpu1 = resource.getrusage(resource.RUSAGE_CHILDREN)
                seconds = time.monotonic() - started
                last = system()
            used = cpu1.ru_utime + cpu1.ru_stime - cpu0.ru_utime - cpu0.ru_stime
            activity = elapsed(first, last, app=used)
            disturbed = activity["other_cpus"] > args.other_cpus
            report(name, {"seconds": round(seconds, 4), **activity, "disturbed": disturbed,
                          "build_cpu_seconds": round(used, 3), "output_tail": result.strip().splitlines()[-3:]})
            if disturbed and not args.trial:
                raise RuntimeError(f"{name} was disturbed by other CPU activity")

        timed("clean-dev", lambda: cargo(["build", *base], cwd=source, timed=True))
        shared = source / "bench/compare/common.rs"
        original = shared.read_text()
        shared.write_text(original.replace("LIMIT 20", "LIMIT 21", 1))
        try:
            timed("edit-dev", lambda: cargo(["build", *base], cwd=source, timed=True))
        finally:
            shared.write_text(original)
        timed("clean-release", lambda: cargo(["build", "--release", *base], cwd=source, timed=True))
        cargo(test, cwd=source, env=env)
        tree_output = cargo(["tree", "--prefix", "none", "--edges", "normal,build", *base], cwd=source)
        timed("suite", lambda: cargo(test, cwd=source, env=env, timed=True))
        packages = {line.removesuffix(" (*)") for line in tree_output.splitlines() if line}
        report("artifacts", {"binary_bytes": binary(app, root=source).stat().st_size, "packages": len(packages)})


METRICS = {
    "throughput": ("rps", "app_cpu_us_per_request"), "fixed": ("p50_us", "p99_us"), "mixed": ("p99_us",),
    "wakeups": ("wakeups_10s",), "clean-dev": ("seconds",), "edit-dev": ("seconds",),
    "clean-release": ("seconds",), "suite": ("seconds",), "artifacts": ("binary_bytes", "packages"),
    **{phase: ("private_kib", "pss_kib", "scope_kib") for phase in ("memory-start", "memory-after", "waiting", "live")},
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seconds", type=float, default=3)
    parser.add_argument("--trial", action="store_true", help="one round, one-second loads, no repeats")
    parser.add_argument("--connections", type=int, default=128)
    parser.add_argument("--pool", type=int, default=16)
    parser.add_argument("--slow-rate", type=int, default=100)
    parser.add_argument("--other-cpus", type=float, default=3)
    parser.add_argument("--attempts", type=int, default=3)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--mote-single-only", action="store_true", help="skip unavailable multi-loop runtime")
    parser.add_argument("--skip-build-timings", action="store_true")
    args = parser.parse_args()
    if args.trial:
        args.rounds, args.seconds, args.attempts = 1, 1, 1
    if not args.trial and args.rounds < 5:
        parser.error("a real run needs at least five rounds; use --trial for a smoke run")
    if not (0 < args.seconds <= 10 and args.connections >= 4 and 1 <= args.attempts <= 3):
        parser.error("requires 0 < seconds <= 10, connections >= 4 and 1 <= attempts <= 3")
    if not DB.startswith("lane_scoreboard") or not DB.replace("_", "").isalnum():
        parser.error("MOTE_DB must be a dedicated lane_scoreboard database, which this script truncates")
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)
    SCRATCH.mkdir(exist_ok=True)
    rng = random.Random(args.seed)
    # Alternate which stack runs first. Randomize the starting stack and the allocator order.
    alternates = list(APPS[1:])
    rng.shuffle(alternates)
    groups = ["mote", *alternates]
    if rng.getrandbits(1):
        groups.reverse()
    samples = defaultdict(list)
    errors = []
    emit({"type": "config", **vars(args), "app_cpus": APP_CPUS, "generator_cpus": GEN_CPUS,
          "pg_cpus": sorted(PG_CPUS), "load": read("/proc/loadavg").strip(),
          "commit": command(["git", "rev-parse", "HEAD"], cwd=ROOT).strip()})

    def collect(app, threads, phase, workload, values):
        if not (values.get("error") or values.get("errors") or (values.get("disturbed") and not args.trial)):
            for metric in METRICS[phase]:
                if metric in values:
                    samples[(app, threads, phase, workload, metric)].append(values[metric])

    def record(app, threads, phase, workload, values):
        emit({"type": "run", "round": round_no, "app": app, "threads": threads, "phase": phase,
              "workload": workload, **values})

    rates = {}
    with (tempfile.TemporaryDirectory(prefix="scoreboard-bins-", dir=SCRATCH) as temp,
          contextlib.ExitStack() as trial_lock):
        output = Path(temp)
        initialize(APPS, output)
        deadline = 0.0

        def trial_budget(phase):
            nonlocal deadline
            needed = 25 if phase in ("memory-start", "memory-after", "wakeups") else 15
            if deadline - time.monotonic() < needed:
                trial_lock.close()
                trial_lock.enter_context(lock(True))
                deadline = time.monotonic() + 48
            return deadline - time.monotonic()
        for round_no in range(1, args.rounds + 1):
            order = groups if round_no % 2 else groups[::-1]

            def run_group(threads, phase, workload="-", rate=0):
                good = {}
                for app in order:
                    if threads == 4 and app == "mote" and args.mote_single_only:
                        emit({"type": "skipped", "round": round_no, "app": app, "threads": threads,
                              "phase": phase, "workload": workload, "reason": "mote multi-loop API unavailable"})
                        continue
                    for attempt in range(1, args.attempts + 1):
                        try:
                            if args.trial:
                                values = runtime(app, threads, phase, workload, args, output, rate, trial_budget(phase))
                            else:
                                with lock(True):
                                    values = runtime(app, threads, phase, workload, args, output, rate)
                            values["disturbed"] = values["other_cpus"] > args.other_cpus
                        except (OSError, RuntimeError, sp.SubprocessError) as err:
                            detail = err.stderr if isinstance(err, sp.CalledProcessError) else str(err)
                            values = {"error": str(detail).strip()[:500], "load_after": read("/proc/loadavg").split()[:3]}
                        record(app, threads, phase, workload, {**values, "attempt": attempt})
                        if not (values.get("error") or values.get("errors") or (values.get("disturbed") and not args.trial)):
                            good[app] = values
                            collect(app, threads, phase, workload, values)
                            break
                    else:
                        errors.append((round_no, app, threads, phase, workload))
                return good

            for threads in (1, 4):
                workloads = list(PATHS)
                rng.shuffle(workloads)
                for workload in workloads:
                    saturated = run_group(threads, "throughput", workload)
                    expected = len(APPS) - int(threads == 4 and args.mote_single_only)
                    key = (threads, workload)
                    if key not in rates and len(saturated) == expected:
                        rates[key] = max(1, int(min(r["rps"] for r in saturated.values()) / 2))
                    if key in rates:
                        run_group(threads, "fixed", workload, rates[key])
                if (threads, "health") in rates:
                    for slow in ("inline", "blocking"):
                        run_group(threads, "mixed", slow, rates[threads, "health"])
            for phase in ("memory-start", "memory-after", "waiting", "live", "wakeups"):
                run_group(1, phase)
            trial_lock.close()
            if not args.skip_build_timings:
                for app in order:
                    for attempt in range(1, args.attempts + 1):
                        completed = []

                        def build_row(phase, values):
                            record(app, 0, phase, "-", {**values, "attempt": attempt})
                            completed.append((phase, values))

                        try:
                            builds(app, args, build_row)
                            for phase, values in completed:
                                collect(app, 0, phase, "-", values)
                            break
                        except (OSError, RuntimeError, sp.SubprocessError) as err:
                            detail = err.stderr if isinstance(err, sp.CalledProcessError) else str(err)
                            emit({"type": "build_error", "round": round_no, "app": app, "attempt": attempt,
                                  "error": str(detail).strip()[-1500:], "load_after": read("/proc/loadavg").split()[:3]})
                    else:
                        errors.append((round_no, app, 0, "builds", "-"))

    print("\nTrial only. The table includes disturbed samples." if args.trial else "\nScoreboard")
    print("\napp             threads  phase          workload  metric                     n    median [range]")
    for (app, threads, phase, workload, metric), data in sorted(samples.items()):
        print(f"{app:15} {threads:7}  {phase:14} {workload:9} {metric:25} {len(data):2}  "
              f"{statistics.median(data):9.3f} [{min(data):.3f}, {max(data):.3f}]")
    emit({"type": "end", "load": read("/proc/loadavg").strip(), "incomplete": errors})
    return bool(errors)


if __name__ == "__main__":
    raise SystemExit(main())
