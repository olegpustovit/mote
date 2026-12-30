#!/usr/bin/env python3
"""Run the comparison on the 24-CPU mote development host. See compare/README.md."""
import argparse
import contextlib
import http.client
import json
import os
import random
import resource
import select
import shutil
import signal
import socket
import statistics
import subprocess as sp
import tempfile
import time
from collections import defaultdict, deque
from pathlib import Path

from quiet import QUIET_CORES, QUIET_WAIT, QuietGuard, QuietTimeout

ROOT = Path(__file__).resolve().parents[1]
COMPARE = ROOT / "bench/compare"
SCRATCH = COMPARE / "target"
MACHINE = Path.home() / ".cache/mote-work"
HZ = os.sysconf("SC_CLK_TCK")
PG_HOST = "127.0.0.1"
PG_PORT = "55432"
PG_CONTAINER = "leanlab-pg"
DB = os.getenv("MOTE_DB", "lane_scoreboard_ready_bench")
DB_POOL = 16
IDLE_SECONDS = 22
MEMORY_PHASES = ("memory-start", "memory-after", "waiting", "live")
SPEED_PHASES = ("throughput", "fixed", "mixed", "health-no-log")
GUARDED_PHASES = (*SPEED_PHASES, "wakeups")
PG_CPUS = set(range(16, 24))
APP_CPUS = {n: f"0-{2*n-1}" for n in range(1, 5)}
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


def command(args, *, timeout=10, merged=False, **kwargs):
    with sp.Popen(args, text=True, stdout=sp.PIPE, stderr=sp.STDOUT if merged else sp.PIPE,
                  start_new_session=True, **kwargs) as child:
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
    line = json.dumps(row, sort_keys=True).replace(str(Path.home()), "~")
    if user := os.getenv("USER"):
        line = line.replace(user, "user")
    print(line, flush=True)


def database(sql, database=DB):
    return command(["podman", "exec", "-e", "PGPASSWORD=lab", PG_CONTAINER, "psql", "-qAtX",
                    "-v", "ON_ERROR_STOP=1", "-h", PG_HOST, "-p", PG_PORT, "-U", "postgres",
                    "-d", database, "-c", sql], timeout=4)


def read(path):
    return Path(path).read_text()


def proc_stat(pid):
    _, fields = read(f"/proc/{pid}/stat").rsplit(")", 1)
    fields = fields.split()
    return (int(fields[11]) + int(fields[12]), int(fields[19]))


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
    for pid, (ticks, start) in tasks1.items():
        if pid in omit:
            continue
        old_ticks, old_start = tasks0.get(pid, (0, start))
        if old_start == start and ticks > old_ticks:
            busiest.append(((ticks - old_ticks) / HZ / interval, pid))
    return {"measured_seconds": round(interval, 4), "load_before": load0, "load_after": load1,
            "busy_cpus": regions, "other_cpus": round(max(0, busy-app-pg-generator)/interval, 3),
            "other_processes": [{"pid": pid, "cpus": round(cpus, 3)}
                                for cpus, pid in sorted(busiest, reverse=True)[:8]]}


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


def pg_pid():
    return int(command(["podman", "inspect", PG_CONTAINER, "--format", "{{.State.Pid}}"], timeout=4))


@contextlib.contextmanager
def pinned_pg(cpus=PG_CPUS):
    pid = pg_pid()
    old = {}
    for p in tree(pid):
        with contextlib.suppress(ProcessLookupError):
            old[p] = sorted(os.sched_getaffinity(p))
    if pid not in old:
        raise ProcessLookupError(pid)
    try:
        affinity({p: sorted(cpus) for p in old})
        yield pid
    finally:
        affinity({p: old.get(p, old[pid]) for p in tree(pid)})


@contextlib.contextmanager
def lock(mode="measure", *, wait_until=None):
    # The wrapper owns the gate and lock. EOF releases its lease early.
    lease = sp.Popen([MACHINE / "machine", mode, "bash", "-c",
                     "echo locked; IFS= read -r -t 55 _ || true"],
                    stdin=sp.PIPE, stdout=sp.PIPE, text=True, start_new_session=True)
    acquired = False
    try:
        if wait_until is not None:
            waiting = max(0, wait_until - time.monotonic())
            if not select.select([lease.stdout], [], [], waiting)[0]:
                raise QuietTimeout()
        acquired = lease.stdout.readline().strip() == "locked"
        if not acquired:
            raise RuntimeError(f"machine {mode} did not acquire the lock")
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


def timeout_run(_signum, _frame):
    raise TimeoutError("measurement exceeded its lock budget")


def stop_run(_signum, _frame):
    raise KeyboardInterrupt


def manifest(app, root=ROOT):
    return root / "bench/compare" / ("mote-app" if app == "mote" else "tokio-app") / "Cargo.toml"


def features(app, loops_ready):
    name = "mimalloc" if app == "tokio-mimalloc" else "loops" if app == "mote" and loops_ready else None
    return ["--features", name] if name else []


def binary(app, profile="release", root=ROOT):
    return manifest(app, root).parent / "target" / profile / ("compare-mote" if app == "mote" else "compare-tokio")


def cargo(args, *, timeout=1200, cwd=ROOT, env=None, timed=False):
    settings = {**os.environ, "CARGO_NET_OFFLINE": "true", **(env or {})}
    if timed:
        settings.pop("CARGO_BUILD_JOBS", None)
        wrapper = []
    else:
        settings["CARGO_BUILD_JOBS"] = "6"
        wrapper = [MACHINE / "machine", "build", "taskset", "-c", "0-7"]
    return command([*wrapper, "cargo", *map(str, args)], cwd=cwd, timeout=timeout, env=settings)


def initialize(apps, output, loops_ready):
    cargo(["build", "--locked", "--release", "--manifest-path", COMPARE / "load/Cargo.toml"])
    for app in apps:
        cargo(["build", "--locked", "--release", f"--manifest-path={manifest(app)}", *features(app, loops_ready)])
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
def server(app, threads, output, port_base=9760, stderr=sp.DEVNULL, *, settings=None):
    port = port_base + APPS.index(app)
    unit = f"lane-scoreboard-{os.getpid()}-{port}.scope"
    with socket.socket() as probe:
        probe.settimeout(.1)
        if probe.connect_ex(("127.0.0.1", port)) == 0:
            raise RuntimeError(f"benchmark port {port} is already in use")
    env = {**os.environ, "APP_LISTEN": f"127.0.0.1:{port}", "APP_THREADS": str(threads),
           "APP_DB_MAX": str(DB_POOL), "APP_DATABASE_URL": f"postgres://postgres:lab@{PG_HOST}:{PG_PORT}/{DB}",
           "APP_REQUEST_LOG": "on", "APP_LIST_FETCH": "stream", **(settings or {})}
    child = sp.Popen(["systemd-run", "--user", "--scope", "--quiet", "--collect", f"--unit={unit}",
                      "taskset", "-c", APP_CPUS[threads], output / app], env=env,
                     stdout=sp.DEVNULL, stderr=stderr, start_new_session=True)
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


def throughput_limit(workload, threads, app_cores, pg_cores, generator_cores):
    if workload in ("read", "list", "write") and pg_cores >= .9 * len(PG_CPUS):
        return "database-bound"
    if generator_cores >= .9 * 4:
        return "generator busy"
    if app_cores >= .9 * threads:
        return "app busy"
    return "limit unresolved"


def rate_status(actual, scheduled):
    fraction = actual / scheduled
    return round(fraction * 100, 2), fraction < .99


def runtime(app, threads, phase, workload, args, output, rate, budget=48):
    signal.setitimer(signal.ITIMER_REAL, budget)
    try:
        # A shared-lock smoke run must leave the database's affinity alone.
        database_scope = contextlib.nullcontext(pg_pid()) if args.busy_trial else pinned_pg()
        settings = {"APP_REQUEST_LOG": "off"} if phase == "health-no-log" else {}
        with database_scope as pg, server(app, threads, output, args.port_base, settings=settings) as (port, pid, cgroup):
            if workload in ("read", "list", "write") or phase == "memory-after":
                database(SEED)
                request(port, "/api/notes/n5")
            if phase in ("memory-start", "wakeups"):
                time.sleep(IDLE_SECONDS)
            pg0 = pg_cpu(tree(pg))
            first = system()
            a0 = scope_cpu(cgroup)
            generator = 0
            gen_pids = []
            if phase in SPEED_PHASES:
                slow = ("/api/slow" if workload == "inline" else "/api/slow-blocking") if phase == "mixed" else None
                results, gen_pids = drive(port, "health" if slow else workload, args, rate=rate, slow=slow)
                counters_ = results[0]
                generator = sum(r["generator_cpus"] for r in results) * (args.seconds + .2)
                values = {**counters_, "scheduled_rps": rate, "offered_connections": args.connections}
                if rate:
                    values["achieved_rate_pct"], values["rate_missed"] = rate_status(values["rps"], rate)
                if slow:
                    values.update(slow_p99_us=results[1]["p99_us"], slow_rps=results[1]["rps"],
                                  errors=values["errors"] + results[1]["errors"])
                    values["slow_achieved_rate_pct"], values["slow_rate_missed"] = rate_status(values["slow_rps"], args.slow_rate)
            elif phase == "memory-after":
                results, gen_pids = drive(port, "list", args)
                generator = results[0]["generator_cpus"] * (args.seconds + .2)
                time.sleep(IDLE_SECONDS)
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
            if phase in ("throughput", "health-no-log") and values["rps"]:
                seconds = args.seconds + .2
                responses = values.get("responses_total", values["rps"] * seconds)
                values["app_cpu_us_per_request"] = round(a * 1e6 / responses, 3)
                values["pg_busy_cores"] = round(pg_used / seconds, 3)
                values["limit"] = throughput_limit(workload, threads, a / seconds, pg_used / seconds, counters_["generator_cpus"])
            if phase in MEMORY_PHASES:
                # The sampler is a separate PostgreSQL session on this dedicated database.
                values["pg_connections"] = int(database("SELECT count(*) FROM pg_stat_activity WHERE "
                    "datname = current_database() AND backend_type = 'client backend' AND pid <> pg_backend_pid()"))
                values["app_threads_observed"] = int(next(line.split()[1] for line in
                    read(f"/proc/{pid}/status").splitlines() if line.startswith("Threads:")))
            return {**values, **activity, "app_cpu_seconds": round(a, 6), "pg_cpu_seconds": round(pg_used, 4),
                    "generator_cpu_seconds": round(generator, 4)}
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)


def copy_sources(target):
    def ignore(_dir, names):
        return set(names) & {".git", "target", "__pycache__", "node_modules"}

    for item in ("apps", "crates", "docs", ".cargo", "bench/compare", "bench/load", "bench/linker.sh", "Cargo.toml", "Cargo.lock"):
        dest = target / item
        dest.parent.mkdir(parents=True, exist_ok=True)
        src = ROOT / item
        if src.is_dir():
            shutil.copytree(src, dest, ignore=ignore)
        else:
            shutil.copy2(src, dest)


def is_disturbed(args, values, audit):
    return (args.busy_trial or values.get("other_cpus", 0) > args.other_cpus
            or audit.get("quiet_after_cores", 0) > QUIET_CORES)


def failed_sample(args, err, audit):
    detail = (err.stderr or err.stdout or str(err)) if isinstance(err, sp.CalledProcessError) else str(err)
    return {"error": str(detail).strip()[:500], "load_after": read("/proc/loadavg").split()[:3],
            "disturbed": is_disturbed(args, {}, audit), **audit}


@contextlib.contextmanager
def build_source(app, args, output, timed_lock):
    with tempfile.TemporaryDirectory(prefix="scoreboard-build-", dir=SCRATCH) as temp:
        source = Path(temp)
        copy_sources(source)
        manifest_arg = f"--manifest-path={manifest(app, source)}"
        flags = features(app, args.mote_loops_ready)
        base = ["--locked", manifest_arg, *flags]
        test = ["t", manifest_arg, "--test", "same", *flags]
        env = {"MOTE_DB": DB, "COMPARE_TEST_PORT": str(args.port_base + 20 + 4*APPS.index(app))}

        def timed(phase, command_args):
            audit = {}
            try:
                with timed_lock(app, 0, phase, "-") as audit:
                    first = system()
                    started = time.monotonic()
                    cpu0 = resource.getrusage(resource.RUSAGE_CHILDREN)
                    result = cargo(command_args, cwd=source, env=env, timed=True, timeout=50)
                    cpu1 = resource.getrusage(resource.RUSAGE_CHILDREN)
                    seconds = time.monotonic() - started
                    last = system()
            except QuietTimeout:
                raise
            except (OSError, RuntimeError, sp.SubprocessError) as err:
                return failed_sample(args, err, audit)
            used = cpu1.ru_utime + cpu1.ru_stime - cpu0.ru_utime - cpu0.ru_stime
            activity = elapsed(first, last, app=used)
            return {"seconds": round(seconds, 4), **activity, **audit,
                    "disturbed": is_disturbed(args, activity, audit),
                    "build_cpu_seconds": round(used, 3), "output": result.strip().splitlines()}

        def measure(phase):
            if phase == "clean-dev":
                shutil.rmtree(manifest(app, source).parent / "target", ignore_errors=True)
                return timed(phase, ["build", *base])
            if phase == "edit-dev":
                cargo(["build", *base], cwd=source, env=env)
                shared = source / "bench/compare/common.rs"
                original = shared.read_text()
                edited = original.replace("LIMIT 20", "LIMIT 21", 1)
                if edited == original:
                    raise RuntimeError("list limit to edit was missing")
                shared.write_text(edited)
                try:
                    return timed(phase, ["build", *base])
                finally:
                    shared.write_text(original)
            if phase == "suite":
                cargo(test, cwd=source, env=env)
                return timed(phase, test)
            tree_output = cargo(["tree", "--prefix", "none", "--edges", "normal,build", *base], cwd=source)
            packages = {line.removesuffix(" (*)") for line in tree_output.splitlines() if line}
            return {"binary_bytes": (output / app).stat().st_size, "packages": len(packages),
                    "disturbed": args.busy_trial}

        yield measure

METRICS = {
    "throughput": ("rps", "app_cpu_us_per_request"), "health-no-log": ("rps", "app_cpu_us_per_request"),
    "fixed": ("p50_us", "p99_us"), "mixed": ("p99_us", "slow_p99_us"),
    "wakeups": ("wakeups_10s",), "clean-dev": ("seconds",), "edit-dev": ("seconds",),
    "suite": ("seconds",), "artifacts": ("binary_bytes", "packages"),
    **{phase: ("private_kib", "pss_kib", "scope_kib", "pg_connections") for phase in MEMORY_PHASES},
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seconds", type=float, default=3)
    parser.add_argument("--trial", action="store_true", help="one round, one-second loads, no repeats")
    parser.add_argument("--busy-trial", action="store_true", help="share the machine and mark all new samples disturbed")
    parser.add_argument("--resume", help="reuse completed samples from an interrupted trial log")
    parser.add_argument("--trial-binaries", help="directory of prepared release binaries for a resumed trial")
    parser.add_argument("--connections", type=int, default=128)
    parser.add_argument("--loops", type=int, choices=(2, 3, 4), default=4)
    parser.add_argument("--port-base", type=int, default=9760)
    parser.add_argument("--slow-rate", type=int, default=100)
    parser.add_argument("--other-cpus", type=float, default=3)
    parser.add_argument("--attempts", type=int, default=3)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--mote-loops-ready", action="store_true",
                        help="enable mote multi-loop rows after wiring the runtime and shared pool")
    parser.add_argument("--mote-single-only", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--skip-build-timings", action="store_true")
    args = parser.parse_args()
    if (args.busy_trial or args.resume or args.trial_binaries) and not args.trial:
        parser.error("busy, resumed, and prebuilt runs are trial only")
    if args.trial:
        args.rounds, args.seconds, args.attempts = 1, 1, 1
    saved = defaultdict(deque)
    if args.resume:
        rows = [json.loads(line) for line in read(args.resume).splitlines() if line.startswith("{")]
        config = next((row for row in rows if row.get("type") == "config"), {})
        keys = ("trial", "seconds", "seed", "loops", "connections", "slow_rate", "mote_loops_ready")
        if (any(config.get(key) != getattr(args, key) for key in keys) or config.get("pool_total") != DB_POOL
                or config.get("idle_seconds") != IDLE_SECONDS):
            parser.error("trial settings differ from the saved round")
        for row in rows:
            if row.get("type") == "run" and not (row.get("error") or row.get("errors")):
                saved[(row["app"], row["threads"], row["phase"], row["workload"])].append(row)
    if not args.trial and args.rounds < 5:
        parser.error("a real run needs at least five rounds; use --trial for a smoke run")
    if not (0 < args.seconds <= 10 and args.connections >= 4 and 1 <= args.attempts <= 3 and args.slow_rate > 0):
        parser.error("requires 0 < seconds <= 10, connections >= 4, 1 <= attempts <= 3 and a positive slow rate")
    if args.mote_single_only and args.mote_loops_ready:
        parser.error("multi-loop mote cannot be enabled and disabled together")
    if not 1024 <= args.port_base <= 65500:
        parser.error("port base must leave room for app and test ports")
    if not DB.startswith("lane_scoreboard") or not DB.replace("_", "").isalnum():
        parser.error("MOTE_DB must be a dedicated lane_scoreboard database, which this script truncates")
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)
    SCRATCH.mkdir(exist_ok=True)
    rng = random.Random(args.seed)
    # Alternate against each Tokio allocator, and reverse allocator order each round.
    alternates = list(APPS[1:])
    rng.shuffle(alternates)
    groups = [alternates[0], "mote", alternates[1]]
    mote_first = bool(rng.getrandbits(1))
    samples = defaultdict(list)
    limits = defaultdict(set)
    disturbed = defaultdict(int)
    missed_rate = defaultdict(int)
    unavailable = defaultdict(set)
    errors = []
    guard = None if args.busy_trial else QuietGuard()
    emit({"type": "config", **vars(args), "app_cpus": APP_CPUS, "generator_cpus": GEN_CPUS,
          "pg_cpus": None if args.busy_trial else sorted(PG_CPUS), "pool_total": DB_POOL, "idle_seconds": IDLE_SECONDS,
          "quiet_guard": None if guard is None else {"max_busy_cores": QUIET_CORES, "wait_seconds": QUIET_WAIT},
          "load": read("/proc/loadavg").strip(),
          "commit": command(["git", "rev-parse", "HEAD"], cwd=ROOT).strip()})

    def collect(app, threads, phase, workload, values):
        for metric in METRICS[phase]:
            if metric in values:
                key = (app, threads, phase, workload, metric)
                missed_rate[key] += bool(values.get("rate_missed") or values.get("slow_rate_missed"))
                if values.get("disturbed"):
                    disturbed[key] += 1
                else:
                    samples[key].append(values[metric])
                    if limit := values.get("limit"):
                        limits[key].add(limit)

    def record(app, threads, phase, workload, values):
        emit({"type": "run", "round": round_no, "app": app, "threads": threads, "phase": phase,
              "workload": workload, **values})

    def skip(app, threads, phase, workload, reason):
        emit({"type": "skipped", "round": round_no, "app": app, "threads": threads,
              "phase": phase, "workload": workload, "reason": reason})
        for metric in METRICS[phase]:
            unavailable[(app, threads, phase, workload, metric)].add(reason)

    def take_sample(app, threads, phase, workload, measure):
        key = (app, threads, phase, workload)
        if previous := saved[key]:
            values = previous.popleft()
            record(*key, {**values, "reused": True})
            collect(*key, values)
            return values
        valid = None
        for attempt in range(1, args.attempts + 1):
            try:
                values = measure()
            except QuietTimeout as err:
                skip(*key, str(err))
                errors.append((round_no, *key))
                return None
            except (OSError, RuntimeError, sp.SubprocessError) as err:
                values = failed_sample(args, err, {})
            record(*key, {**values, "attempt": attempt})
            if not (values.get("error") or values.get("errors")):
                collect(*key, values)
                if not values.get("disturbed"):
                    return values
                valid = values
            if attempt < args.attempts:
                yield
        if valid is None:
            skip(*key, "all samples failed")
            errors.append((round_no, *key))
        else:
            skip(*key, "no undisturbed sample")
        # A smoke round can use a disturbed rate to exercise dependent rows.
        return valid if args.trial else None

    def take_group(entries):
        good = defaultdict(list)
        pending = deque((app, take_sample(app, *fields, measure)) for app, fields, measure in entries)
        while pending:
            app, attempts = pending.popleft()
            try:
                next(attempts)
            except StopIteration as done:
                if done.value is not None:
                    good[app].append(done.value)
            else:
                pending.append((app, attempts))
        return good

    @contextlib.contextmanager
    def timed_lock(app, threads, phase, workload):
        if guard is None:
            with lock("build"):
                yield {}
            return

        def on_busy(cores):
            emit({"type": "quiet_wait", "round": round_no, "app": app, "threads": threads,
                  "phase": phase, "workload": workload, "busy_cores": cores,
                  "reason": "host busy before sample, released measure lock"})

        with guard.sample(lambda deadline: lock(wait_until=deadline), on_busy) as audit:
            yield audit

    rates = {}
    with (tempfile.TemporaryDirectory(prefix="scoreboard-bins-", dir=SCRATCH) as temp,
          contextlib.ExitStack() as trial_lock):
        output = Path(temp)
        if args.trial_binaries:
            for app in APPS:
                shutil.copy2(Path(args.trial_binaries) / app, output / app)
        else:
            initialize(APPS, output, args.mote_loops_ready)
        deadline = 0.0

        def trial_budget(phase):
            nonlocal deadline
            needed = {"memory-start": 32, "memory-after": 39, "wakeups": 43}.get(phase, 15)
            if deadline - time.monotonic() < needed:
                trial_lock.close()
                trial_lock.enter_context(lock("build"))
                deadline = time.monotonic() + 48
            return deadline - time.monotonic()
        for round_no in range(1, args.rounds + 1):
            order = groups if round_no % 2 else groups[::-1]

            def no_matched_rate(threads, phase, workload, source):
                reason = f"no matched throughput rate for {source}"
                for app in APPS:
                    skip(app, threads, phase, workload,
                         "mote multi-loop API unavailable" if app == "mote" and threads > 1 and not args.mote_loops_ready else reason)
                errors.append((round_no, threads, phase, workload, reason))

            def run_group(threads, phase, workload="-", rate=0, only=None):
                eligible = threads == 1 or args.mote_loops_ready
                if only:
                    paired = only
                elif eligible:
                    paired = [order[0], "mote", order[-1], "mote"]
                    if mote_first == bool(round_no % 2):
                        paired = [paired[-1], *paired[:-1]]
                else:
                    paired = [order[0], order[-1]]
                    skip("mote", threads, phase, workload, "mote multi-loop API unavailable")
                def measure(app):
                    audit = {}
                    try:
                        if args.busy_trial:
                            values = runtime(app, threads, phase, workload, args, output, rate, trial_budget(phase))
                        elif phase in GUARDED_PHASES:
                            with timed_lock(app, threads, phase, workload) as audit:
                                values = runtime(app, threads, phase, workload, args, output, rate, budget=40)
                        else:
                            with lock():
                                values = runtime(app, threads, phase, workload, args, output, rate)
                        values["disturbed"] = is_disturbed(args, values, audit)
                    except QuietTimeout:
                        raise
                    except (OSError, RuntimeError, sp.SubprocessError) as err:
                        values = failed_sample(args, err, audit)
                    return {**values, **audit}

                return take_group((app, (threads, phase, workload), lambda app=app: measure(app)) for app in paired)

            for threads in (1, args.loops):
                workloads = list(PATHS)
                rng.shuffle(workloads)
                for workload in workloads:
                    saturated = run_group(threads, "throughput", workload)
                    expected = len(APPS) - int(threads > 1 and not args.mote_loops_ready)
                    key = (threads, workload)
                    if key not in rates and len(saturated) == expected:
                        rates[key] = max(1, int(min(statistics.median(r["rps"] for r in group) for group in saturated.values()) / 2))
                    if key in rates:
                        run_group(threads, "fixed", workload, rates[key])
                    else:
                        no_matched_rate(threads, "fixed", workload, workload)
                for slow in ("inline", "blocking"):
                    if (threads, "health") in rates:
                        run_group(threads, "mixed", slow, rates[threads, "health"])
                    else:
                        no_matched_rate(threads, "mixed", slow, "health")
                for phase in MEMORY_PHASES:
                    run_group(threads, phase)
            run_group(1, "health-no-log", "health", only=("tokio-glibc",))
            run_group(1, "wakeups")
            trial_lock.close()
            if not args.skip_build_timings:
                with contextlib.ExitStack() as sources:
                    builders = {app: sources.enter_context(build_source(app, args, output, timed_lock)) for app in order}
                    for phase in ("clean-dev", "edit-dev", "suite", "artifacts"):
                        take_group((app, (0, phase, "-"), lambda app=app: builders[app](phase)) for app in order)

    print("\nTrial only." if args.trial else "\nScoreboard")
    print("Runtime pairs normally have two mote samples and one per Tokio allocator per round.")
    print("Mote may drop request log lines when the reader stalls. Tokio writes each line synchronously.")
    print("Hyper adds a Date header. Timeouts and HTTP parser strictness differ. Events have no replay history.")
    print("For database-bound rows, compare app CPU per request alongside throughput.")
    print("\napp             threads  phase          workload  metric                     n  disturbed  rate missed  median [range]  limit or reason")
    for key in sorted(samples.keys() | disturbed.keys() | unavailable.keys()):
        app, threads, phase, workload, metric = key
        line = f"{app:15} {threads:7}  {phase:14} {workload:9} {metric:25}"
        data = samples.get(key, [])
        counts = f"{len(data):2} {disturbed[key]:10} {missed_rate[key]:12}"
        if data:
            print(f"{line} {counts} {statistics.median(data):9.3f} [{min(data):.3f}, {max(data):.3f}]  {', '.join(sorted(limits[key]))}".rstrip())
        else:
            print(f"{line} {counts} {'':21}  {', '.join(sorted(unavailable[key]))}".rstrip())
    emit({"type": "end", "load": read("/proc/loadavg").strip(), "incomplete": errors})
    return bool(errors)


if __name__ == "__main__":
    raise SystemExit(main())
