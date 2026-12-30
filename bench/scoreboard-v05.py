#!/usr/bin/env python3
"""Released-version and pool/worker sweeps. See compare/v05.md."""
import argparse
import contextlib
import csv
import hashlib
import http.client
import json
import os
import re
import resource
import select
import shutil
import signal
import socket
import statistics
import subprocess as sp
import tarfile
import time
from collections import Counter, defaultdict
from datetime import datetime
from pathlib import Path

import scoreboard as old
from quiet import QuietTimeout, busy_cores

ROOT = old.ROOT
MACHINE = old.MACHINE / "machine"
PATHS = {k: old.PATHS[k] for k in ("health", "read", "list", "write")}
POOLS = (2, 4, 8, 16)
APP_CPUS = set(range(8))
PG_CPUS = set(range(8, 14))
LOAD_CPUS = set(range(14, 24))
MIXED_CPUS = APP_CPUS | PG_CPUS | LOAD_CPUS
APP_ALL = len(APP_CPUS)
RELEASE_TARGET = "x86_64-unknown-linux-gnu"
PLACEMENT = "fixed-performance-cores-v2"
SEED = old.SEED + "; ANALYZE notes;"
PLANS = ("EXPLAIN (COSTS OFF) SELECT id, title, body, created_at FROM notes WHERE id = 'n5'; "
         "EXPLAIN (COSTS OFF) SELECT id, title, body, created_at FROM notes ORDER BY created_at DESC, id LIMIT 20;")
TARGETS = (("mote-1", 1), ("mote-2", 2), ("mote-4", 4), ("mote-all", APP_ALL))
DB = os.getenv("MOTE_DB", "lane_scoreboard_v05")
if not re.fullmatch(r"lane_scoreboard[a-z0-9_]{0,40}", DB):
    raise SystemExit("MOTE_DB must name a dedicated lane_scoreboard database")


def emit(event, **row):
    line = json.dumps({"event": event, **row}, sort_keys=True)
    line = line.replace(str(Path.home()), "~")
    if user := os.getenv("USER"):
        line = re.sub(rf"\b{re.escape(user)}\b", "user", line)
    line = re.sub(r"postgres(?:ql)?://[^\s\"']+", "<postgres-url>", line)
    print(line, flush=True)


# Another project's test processes on the same computer: a run beside them is discarded. Name them in MOTE_FOREIGN_PROCESS.
FOREIGN = __import__("os").environ.get("MOTE_FOREIGN_PROCESS", "").encode()


def host():
    e = Path("/proc/sys/net/netfilter")
    count, maximum = (int((e / f"nf_conntrack_{n}").read_text()) for n in ("count", "max"))
    workers = []
    for path in Path("/proc").iterdir():
        if path.name.isdecimal():
            try:
                for name in (path / "cmdline").read_bytes().split(b"\0")[:2]:
                    if FOREIGN and FOREIGN in name.rsplit(b"/", 1)[-1].replace(b"_", b"-"):
                        workers.append(int(path.name))
                        break
            except (FileNotFoundError, ProcessLookupError, PermissionError):
                pass
    return {"uptime": old.command(["uptime"]).strip(), "conntrack_count": count, "conntrack_max": maximum,
            "foreign_test": sorted(workers)}


def unsuitable(snapshot):
    return snapshot["conntrack_count"] > .8 * snapshot["conntrack_max"] or bool(snapshot["foreign_test"])


def foreign_cpu(a, b, omit):
    start, _, _, processes = a
    end, _, _, now = b
    values = []
    for pid, (ticks, born) in now.items():
        if pid in omit:
            continue
        earlier, first_born = processes.get(pid, (0, born))
        if born == first_born and ticks > earlier:
            values.append(((ticks - earlier) / old.HZ / (end - start), pid))
    return sum(cpu for cpu, _ in values), sorted(values, reverse=True)[:8]


def pcpu(path):
    return old.scope_cpu(path)


def pg_scope(pid):
    return Path("/sys/fs/cgroup") / old.read(f"/proc/{pid}/cgroup").split("::", 1)[1].strip().lstrip("/")


def cpu_list(ids):
    return ",".join(map(str, sorted(ids)))


def cpu_masks(pids, expected):
    good = 0
    bad = {}
    seen = []
    for pid in map(int, pids):
        try:
            actual = os.sched_getaffinity(pid)
        except ProcessLookupError:
            continue
        seen.append(pid)
        if actual == expected:
            good += 1
        else:
            bad[pid] = sorted(actual)
    return {"pids": seen, "matched": good, "different": bad}


class Instructions:
    """Count user-mode instructions for live threads, including new descendants."""

    def __init__(self, pids, *, postgres=False, mixed=False):
        self.pids = pids
        self.postgres = postgres
        self.mixed = mixed
        self.result = {}

    def command(self, name):
        os.write(self.control, (name + "\n").encode())
        if not select.select([self.ack], [], [], 1)[0] or os.read(self.ack, 128).strip(b"\0\n") != b"ack":
            raise RuntimeError(f"perf did not acknowledge {name}")

    def __enter__(self):
        reader, self.control = os.pipe()
        self.ack, writer = os.pipe()
        self.job = None
        try:
            self.job = sp.Popen([*(["podman", "unshare"] if self.postgres else []),
                                 "perf", "stat", "--no-big-num", "-x", ",", "-e",
                                 "instructions:u" if self.mixed else "cpu_core/instructions/u",
                                 "--delay=-1", "--control", f"fd:{reader},{writer}", "-p", cpu_list(self.pids)],
                                pass_fds=(reader, writer), stdout=sp.DEVNULL, stderr=sp.PIPE,
                                text=True, start_new_session=True)
            self.command("enable")
        except (OSError, RuntimeError) as err:
            self.result["error"] = str(err)
        finally:
            os.close(reader)
            os.close(writer)
        return self

    def __exit__(self, *_):
        try:
            if self.job is None:
                return
            if self.job.poll() is None:
                with contextlib.suppress(OSError, RuntimeError):
                    self.command("disable")
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(self.job.pid, signal.SIGINT)
            try:
                _, output = self.job.communicate(timeout=1)
            except sp.TimeoutExpired:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(self.job.pid, signal.SIGKILL)
                _, output = self.job.communicate(timeout=1)
            self.result["perf"] = output.strip().splitlines()
            counts = []
            for line in self.result["perf"]:
                columns = line.split(",")
                if len(columns) >= 5 and "instructions" in columns[2] and columns[0].isdigit():
                    if not self.mixed and float(columns[4]) < 98:
                        self.result["error"] = "hardware counter ran for less than 98% of its enabled time"
                    counts.append(int(columns[0]))
            if counts and "error" not in self.result:
                self.result["total"] = sum(counts)
            elif "error" not in self.result:
                self.result["error"] = "perf returned no retired instructions"
        finally:
            os.close(self.control)
            os.close(self.ack)


class Board:
    def __init__(self, args):
        self.args = args
        self.work = args.work.resolve()
        self.work.mkdir(parents=True, exist_ok=True)
        self.bins = self.work / "bins"
        self.bins.mkdir(exist_ok=True)
        self.revisions = {"old": self.commit(args.baseline), "new": self.commit(args.mote_ref)}
        self.done = defaultdict(dict)
        self.database_slots = set()
        self.lease_end = None
        self.deadline = time.monotonic() + args.queue_hours * 3600
        for path in args.resume:
            for line in path.read_text().splitlines():
                try:
                    row = json.loads(line)
                    if row["event"] == "sample" and not row["disturbed"]:
                        if row["protocol"] != self.protocol:
                            continue
                        self.done[row["phase"]][tuple(row["key"])] = row["values"]
                except (KeyError, ValueError):
                    pass

    @property
    def protocol(self):
        return [self.revisions["old"], self.revisions["new"], self.args.seconds,
                self.args.clients, self.args.generator_threads, self.args.trial, PLACEMENT, RELEASE_TARGET, "analyzed-notes"]

    def commit(self, ref):
        return old.command(["git", "rev-parse", f"{ref}^{{commit}}"], cwd=ROOT).strip()

    def cargo(self, args, cwd, *, counted=False, seconds=1200, target=None):
        env = {**os.environ, "CARGO_NET_OFFLINE": "true"}
        env.pop("CARGO_BUILD_JOBS", None)
        if target:
            env["CARGO_TARGET_DIR"] = str(target)
        else:
            env.pop("CARGO_TARGET_DIR", None)
        if not counted:
            env["CARGO_BUILD_JOBS"] = "6"
        return old.command([*([] if counted else [MACHINE, "build"]), "cargo", *args],
                           cwd=cwd, env=env, timeout=seconds, merged=True)

    def archive(self, label, ref, *, fixture=False):
        root = self.work / "src" / label
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(parents=True)
        with sp.Popen(["git", "archive", ref], cwd=ROOT, stdout=sp.PIPE) as archive:
            with tarfile.open(fileobj=archive.stdout, mode="r|") as files:
                files.extractall(root, filter="data")
            if archive.wait() != 0:
                raise RuntimeError(f"git archive failed for {ref}")
        if fixture:
            for item in ("common.rs", "same.rs", "mote-app/Cargo.toml", "mote-app/Cargo.lock", "mote-app/src/main.rs"):
                output = root / "bench/compare" / item
                output.parent.mkdir(exist_ok=True, parents=True)
                shutil.copyfile(old.COMPARE / item, output)
            for item in ("dist/index.html", "dist/assets/app-1a2b3c4d.js", "dist/assets/app-1a2b3c4d.js.br",
                         "migrations/0001_init.sql"):
                shutil.copyfile(ROOT / "apps/notes" / item, root / "apps/notes" / item)
            import tomllib
            ver = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["version"]
            lock = root / "bench/compare/mote-app/Cargo.lock"
            lock.write_text(re.sub(r'(name = "mote(?:-pg)?"\nversion = ")[^"]+', rf'\g<1>{ver}', lock.read_text()))
        return root

    def prepare(self):
        for label, ref in self.revisions.items():
            root = self.archive(label, ref, fixture=True)
            target = self.work / "release" / label
            shutil.rmtree(target, ignore_errors=True)
            self.cargo(["build", "--locked", "--release", "--target", RELEASE_TARGET,
                        "--manifest-path=bench/compare/mote-app/Cargo.toml",
                        *(["--features=loops"] if label == "new" else [])], root, target=target)
            shutil.copy2(target / RELEASE_TARGET / "release/compare-mote", self.bins / label)
        for label, artifact in (("tokio-app", "compare-tokio"), ("load", "load")):
            target = self.work / "release" / label
            shutil.rmtree(target, ignore_errors=True)
            self.cargo(["build", "--locked", "--release", "--target", RELEASE_TARGET,
                        f"--manifest-path=bench/compare/{label}/Cargo.toml"],
                       ROOT, target=target)
            shutil.copy2(target / RELEASE_TARGET / "release" / artifact, self.bins / ("tokio" if label == "tokio-app" else label))
        emit("artifacts", protocol=self.protocol, bytes={p.name: p.stat().st_size for p in self.bins.iterdir()})

    def artifact_identity(self):
        found = {}
        for path in sorted(self.bins.iterdir()):
            if not path.is_file():
                continue
            elf = old.command(["readelf", "-hl", path])
            if "X86-64" not in elf or "[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]" not in elf:
                raise RuntimeError(f"{path.name} is not a dynamically linked {RELEASE_TARGET} executable")
            found[path.name] = {"sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                                "bytes": path.stat().st_size, "elf_interpreter": "/lib64/ld-linux-x86-64.so.2"}
        return found

    def db(self, slot):
        database = f"{DB}_{slot}"
        if slot not in self.database_slots:
            if not old.database(f"SELECT 1 FROM pg_database WHERE datname = '{database}'", "postgres").strip():
                old.database(f"CREATE DATABASE {database}", "postgres")
            self.database_slots.add(slot)
        return database

    @contextlib.contextmanager
    def server(self, binary, threads, pool, slot, *, mixed=False):
        port = self.args.port + slot
        with socket.socket() as test:
            test.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            test.bind(("127.0.0.1", port))
        db = self.db(slot)
        unit = f"lane-scoreboard-v05-{os.getpid()}-{port}.scope"
        env = {**os.environ, "APP_LISTEN": f"127.0.0.1:{port}", "APP_THREADS": str(threads),
               "APP_DB_MAX": str(pool), "APP_DATABASE_URL": f"postgres://postgres:lab@127.0.0.1:55432/{db}",
               "APP_REQUEST_LOG": "on", "APP_LIST_FETCH": "stream", "APP_TOKIO_DEFAULT": "1" if threads == APP_ALL or mixed else "0",
               "APP_TOKIO_ONE_WORKER": "1" if threads == 1 else "0"}
        with sp.Popen(["systemd-run", "--user", "--scope", "--quiet", "--collect", f"--unit={unit}",
                       "taskset", "-c", cpu_list(MIXED_CPUS if mixed else APP_CPUS), self.bins / binary], env=env,
                      stdout=sp.DEVNULL, stderr=sp.DEVNULL, start_new_session=True) as child:
            try:
                end = time.monotonic() + 4
                while True:
                    try:
                        self.http(port, "/healthz", 200)
                        break
                    except OSError:
                        if time.monotonic() > end or child.poll() is not None:
                            raise RuntimeError(f"{binary} did not start, exit={child.poll()}")
                        time.sleep(.02)
                group = pg_scope(child.pid)
                if group.name != unit:
                    raise RuntimeError(f"{binary} did not enter its scope")
                yield port, child.pid, group, db
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=4.5)
                    except sp.TimeoutExpired:
                        child.kill()
                        child.wait(timeout=1)

    @staticmethod
    def http(port, path, status, body=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
        try:
            conn.request("POST" if body else "GET", path, body,
                         {"content-type": "application/json"} if body else {})
            response = conn.getresponse()
            payload = response.read()
            if response.status != status:
                raise RuntimeError(f"{path} returned {response.status}, expected {status}")
            return payload
        finally:
            conn.close()

    @staticmethod
    def seed(db):
        return old.database(SEED + PLANS, db).splitlines()

    def parity(self):
        equal = {}
        for binary in ("old", "new", "tokio"):
            with self.server(binary, 1, 16, 0) as (port, _, _, db):
                plans = self.seed(db)
                rows = {k: self.http(port, PATHS[k], 200) for k in ("health", "read", "list")}
                blob = self.http(port, "/api/notes", 201, b'{"title":"load","body":"hello"}')
                row = json.loads(blob)
                if not re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}", row["id"]):
                    raise RuntimeError("write did not return a UUIDv7")
                if self.http(port, "/api/notes/" + row["id"], 200) != blob:
                    raise RuntimeError("insert response and read-back bytes differ")
                datetime.fromisoformat(row["createdAt"])
                # Preserve all bytes outside the two database-generated values.
                rows["write"] = blob.replace(row["id"].encode(), b"<id>").replace(str(row["createdAt"]).encode(), b"<time>")
                equal[binary] = {k: hashlib.sha256(v).hexdigest() for k, v in rows.items()}
        emit("response_parity", digests=equal, plans=plans)
        if len({json.dumps(x, sort_keys=True) for x in equal.values()}) != 1:
            raise RuntimeError("comparison bodies differed")

    @contextlib.contextmanager
    def measurement_batch(self, *, wait_until=None):
        if self.lease_end is not None:
            yield self.lease_end
            return
        with old.lock(wait_until=min(self.deadline, wait_until) if wait_until is not None else self.deadline):
            self.lease_end = time.monotonic() + 52
            try:
                yield self.lease_end
            finally:
                self.lease_end = None

    def series(self, phase, key, work, *, attempts=None, use_cache=True, wait_until=None):
        key = tuple(key)
        if use_cache and key in self.done[phase]:
            return self.done[phase][key]
        for attempt in range(1, (attempts or self.args.attempts) + 1):
            a = time.monotonic()
            if a >= self.deadline:
                raise TimeoutError("scoreboard queue wait budget exhausted")
            with self.measurement_batch(wait_until=wait_until) as end:
                before = host()
                quiet_before = busy_cores()
                if quiet_before > 2 or unsuitable(before):
                    emit("rejected", phase=phase, key=key, attempt=attempt, host=before, quiet_cores=quiet_before)
                else:
                    signal.signal(signal.SIGALRM, old.timeout_run)
                    signal.setitimer(signal.ITIMER_REAL, max(.01, min(48, end - time.monotonic() - 3)))
                    try:
                        values = work()
                    except (OSError, RuntimeError, sp.SubprocessError) as err:
                        values = {"error": str(err)}
                    finally:
                        signal.setitimer(signal.ITIMER_REAL, 0)
                    after = host()
                    quiet_after = busy_cores()
                    disturbed = (quiet_after > 2 or unsuitable(after) or "error" in values
                                 or values.get("other_cpus", 0) > 2 or values.get("invalid", False))
                    emit("sample", protocol=self.protocol, phase=phase, key=key, attempt=attempt,
                         before=before, after=after, quiet_before=quiet_before, quiet_after=quiet_after,
                         disturbed=disturbed, values=values)
                    if not disturbed:
                        self.done[phase][key] = values
                        return values
            # If no load was run, give the quiet guard more chances without holding the machine.
            if self.lease_end is None and (quiet_before > 2 or unsuitable(before)):
                time.sleep(2)
        return None

    def workload(self, app, postgres, path, workers, *, mixed=False):
        port, pid, cgroup, _ = app
        pg = pg_scope(postgres)
        pre = cpu_masks(old.tree(postgres), PG_CPUS)
        app_affinity = MIXED_CPUS if mixed else APP_CPUS
        app_pre = cpu_masks((x.name for x in Path(f"/proc/{pid}/task").iterdir()), app_affinity)
        argv = ["taskset", "-c", cpu_list(LOAD_CPUS), self.bins / "load", f"127.0.0.1:{port}", "drive",
                path, str(self.args.clients), str(self.args.seconds), str(workers)]
        with Instructions([pid], mixed=mixed) as app_hw, Instructions(pre["pids"], postgres=True) as pg_hw:
            original = old.system()
            c0, pg0 = pcpu(cgroup), pcpu(pg)
            with sp.Popen(argv, text=True, stdout=sp.PIPE, stderr=sp.PIPE) as job:
                try:
                    time.sleep(.2 + self.args.seconds / 2)
                    mem = old.memory(pid, cgroup)
                    tasks = list(Path(f"/proc/{pid}/task").iterdir())
                    names = []
                    for entry in tasks:
                        with contextlib.suppress(FileNotFoundError, ProcessLookupError):
                            names.append((entry / "comm").read_text().strip())
                    engine_workers = max(names.count("mote-loop") + 1, names.count("tokio-rt-worker"))
                    midway = cpu_masks(old.tree(postgres), PG_CPUS)
                    app_mid = cpu_masks((x.name for x in tasks), app_affinity)
                    load_mid = cpu_masks((x.name for x in Path(f"/proc/{job.pid}/task").iterdir()), LOAD_CPUS)
                    mid = host()
                    values = old.finish(job, self.args.seconds + 2)
                finally:
                    if job.poll() is None:
                        job.kill()
                        job.communicate(timeout=1)
            pg_used, app_used = pcpu(pg) - pg0, pcpu(cgroup) - c0
            end = old.system()
            final = cpu_masks(old.tree(postgres), PG_CPUS)
        pg_ids = set(map(int, (pg / "cgroup.procs").read_text().split()))
        foreign, top = foreign_cpu(original, end, {os.getpid(), pid, job.pid, *pg_ids,
                                                   *(x.job.pid for x in (app_hw, pg_hw) if x.job)})
        count = values["responses_total"] - values["errors_total"]
        duration = self.args.seconds + .2
        verified_pg = all(postgres in snap["pids"] and not snap["different"] for snap in (pre, midway, final))
        verified_app = all(pid in snap["pids"] and not snap["different"] for snap in (app_pre, app_mid))
        verified_load = job.pid in load_mid["pids"] and not load_mid["different"]
        values.update(app_cpu_us=app_used * 1e6 / max(1, count), pg_cpu_us=pg_used * 1e6 / max(1, count),
                      app_cores=app_used / duration, pg_cores=pg_used / duration, other_cpus=foreign,
                      foreign_processes=top, under_load=mem, during=mid, placement="mixed cores" if mixed else PLACEMENT,
                      pg_affinity={"before": pre, "during": midway, "after": final,
                                   "new_pids": sorted((set(midway["pids"]) | set(final["pids"])) - set(pre["pids"]))},
                      app_affinity={"before": app_pre, "during": app_mid}, load_affinity=load_mid,
                      instructions={"app": app_hw.result, "postgres": pg_hw.result},
                      invalid=bool(values["errors_total"] or not count or unsuitable(mid) or not verified_pg
                                   or not verified_app or not verified_load or "error" in app_hw.result),
                      generator_threads=workers)
        for label, counter in (("app", app_hw), ("pg", pg_hw)):
            if count and "total" in counter.result:
                values[f"{label}_instructions_per_request"] = counter.result["total"] / count
        elapsed = end[0] - original[0]
        def region(cpus):
            return sum(end[2][f"cpu{n}"] - original[2][f"cpu{n}"] for n in cpus) / old.HZ

        pg_region, generator_region = region(PG_CPUS), region(LOAD_CPUS)
        values.update(workers_observed=engine_workers, pg_region_cores=pg_region / elapsed,
                      generator_region_cores=generator_region / elapsed)
        if count and not mixed:
            app_region = region(APP_CPUS)
            values.update(app_region_cpu_us=app_region * 1e6 / count, pg_region_cpu_us=pg_region * 1e6 / count,
                          app_region_cores=app_region / elapsed)
        values["limit"] = ("unresolved (shared CPU sets)" if mixed else
                           "generator busy" if (values.get("generator_worker_peak", 0) >= .9
                                                 or values["generator_region_cores"] >= .9 * len(LOAD_CPUS)) else
                           "database-bound" if values["pg_region_cores"] >= .9 * len(PG_CPUS) and path != "/healthz" else
                           "app busy" if values.get("app_region_cores", 0) >= .9 * engine_workers else "unresolved")
        return values

    @staticmethod
    def connections(db):
        return int(old.database("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                                "AND backend_type='client backend' AND pid<>pg_backend_pid()", db))

    def snapshot(self, app):
        _, pid, group, db = app
        return {**old.memory(pid, group), "pg_connections": self.connections(db)}

    def runtime(self, phase, key, binary, threads, pool, *, mixed=False):
        def measure():
            with old.pinned_pg(PG_CPUS) as postgres, self.server(binary, threads, pool, 0, mixed=mixed) as app:
                plans = self.seed(app[3])
                out = {"workloads": {}, "postgres_plans": plans}
                for name, path in PATHS.items():
                    out["workloads"][name] = self.workload(app, postgres, path, self.args.generator_threads, mixed=mixed)
                rows = out["workloads"].values()
                out.update(other_cpus=max(x["other_cpus"] for x in rows), invalid=any(x["invalid"] for x in rows))
                return out
        return self.series(phase, key, measure, attempts=1 if self.lease_end is not None else None)

    def versions(self):
        for round_ in range(1, self.args.rounds + 1):
            order = ("old", "new") if round_ % 2 else ("new", "old")
            for _ in range(self.args.attempts):
                if all((round_, name) in self.done[phase] for name in order
                       for phase in ("version", "clean-dev", "edit-dev")):
                    break
                with self.measurement_batch() as end:
                    for name in order:
                        if end - time.monotonic() > 19:
                            self.runtime("version", [round_, name], name, 1, 16)
                    for name in order:
                        if end - time.monotonic() > 13:
                            self.build_times(round_, name)

    def build_times(self, round_, name):
        if all((round_, name) in self.done[p] for p in ("clean-dev", "edit-dev")):
            return
        label = f"notes-{name}"
        src = self.work / "src" / label
        if not src.is_dir():
            src = self.archive(label, self.revisions[name])
        target = self.work / "dev" / name
        if (round_, name) in self.done["clean-dev"] and (round_, name) not in self.done["edit-dev"]:
            target.mkdir(parents=True, exist_ok=True)
            self.cargo(["build", "--locked", "-p", "notes"], src, counted=True, seconds=6, target=target)
        flags = ["build", "--locked", "-p", "notes"]

        def timed():
            begin = time.monotonic()
            first = old.system()
            cpu0 = resource.getrusage(resource.RUSAGE_CHILDREN)
            output = self.cargo(flags, src, counted=True, seconds=45, target=target)
            cpu1 = resource.getrusage(resource.RUSAGE_CHILDREN)
            seconds = time.monotonic() - begin
            cpu = cpu1.ru_utime + cpu1.ru_stime - cpu0.ru_utime - cpu0.ru_stime
            last = old.system()
            busy = (last[2]["cpu"] - first[2]["cpu"]) / old.HZ
            return {"seconds": seconds, "build_cpu_seconds": cpu, "other_cpus": max(0, busy - cpu) / seconds,
                    "command": ["cargo", *flags], "output": output.splitlines()}

        def clean():
            shutil.rmtree(target, ignore_errors=True)
            return timed()

        if self.series("clean-dev", [round_, name], clean, attempts=1) is None:
            return
        file = src / "apps/notes/src/main.rs"
        original = file.read_text()
        # Alternate a harmless edit to the application source. Restore the warm baseline before every retry.
        def edit():
            file.write_text(original + "\n// scoreboard edit\n")
            try:
                return timed()
            finally:
                file.write_text(original)
                self.cargo(flags, src, counted=True, seconds=6, target=target)
        self.series("edit-dev", [round_, name], edit, attempts=1)

    def tail_memory(self, pending, horizon):
        while pending:
            done, key, app, lifecycle = min(pending, key=lambda x: x[0])
            due = done + 60
            if due - time.monotonic() > horizon:
                break
            pending.remove((done, key, app, lifecycle))
            try:
                # An early lease still has time for both guards before it expires.
                time.sleep(max(0, due - time.monotonic() - self.args.memory_ahead))

                def take():
                    time.sleep(max(0, due - time.monotonic()))
                    age = time.monotonic() - done
                    return {**self.snapshot(app), "age_s": age, "invalid": not 60 <= age < 62}

                try:
                    self.series("memory-60", key, take, attempts=1, wait_until=due + .75)
                except QuietTimeout:
                    emit("rejected", phase="memory-60", key=key, host=host(),
                         reason="measurement lease unavailable within the 60-second window",
                         age_s=time.monotonic() - done)
            finally:
                lifecycle.close()

    def matrix_load(self, key, app, *, memory_retry=False):
        state = {}

        def measure():
            with old.pinned_pg(PG_CPUS) as postgres:
                idle = self.snapshot(app)
                plans = self.seed(app[3])
                rows = {}
                for name, path in PATHS.items():
                    rows[name] = self.workload(app, postgres, path, self.args.generator_threads)
                    rows[name]["pg_connections"] = self.connections(app[3])
                state["done"] = end = time.monotonic()
                time.sleep(max(0, end + 10 - time.monotonic()))
                age = time.monotonic() - end
                after = self.snapshot(app)
                # Check that the observed pool never grows past the configured total.
                limit = key[2]
                return {"workloads": rows, "postgres_plans": plans, "idle": idle, "after_10": after, "age_10_s": age,
                        "other_cpus": max(x["other_cpus"] for x in rows.values()),
                        "invalid": (any(x["invalid"] for x in rows.values()) or max(idle["pg_connections"],
                                    after["pg_connections"], *(x["pg_connections"] for x in rows.values())) > limit)}

        phase = "matrix-memory-retry" if memory_retry else "matrix"
        return self.series(phase, key, measure, attempts=1, use_cache=False), state.get("done")

    def matrix(self):
        pending = []
        with contextlib.ExitStack() as all_servers:
            for round_ in range(1, self.args.rounds + 1):
                pools = self.args.pools if round_ % 2 else self.args.pools[::-1]
                for pool in pools:
                    order = TARGETS if round_ % 2 else TARGETS[::-1]
                    jobs = []
                    for name, threads in order:
                        other = ("tokio-1", 1) if threads in (1, 2) else ("tokio-default", APP_ALL)
                        pair = ((name, "new", threads), (other[0], "tokio", other[1]))
                        for group, binary, n in pair if round_ % 2 else pair[::-1]:
                            key = (round_, group, pool, name)
                            measured = key in self.done["matrix"]
                            retry_memory = measured and self.args.retry_late and key not in self.done["memory-60"]
                            if retry_memory or (not measured and not self.args.late_only):
                                jobs.append((key, binary, n))
                    self.tail_memory(pending, horizon=float("inf"))
                    for retry in range(self.args.attempts):
                        if not jobs:
                            break
                        with old.lock("build", wait_until=self.deadline):
                            batch = []
                            for slot, (key, binary, n) in enumerate(jobs, 1):
                                lifecycle = all_servers.enter_context(contextlib.ExitStack())
                                app = lifecycle.enter_context(self.server(binary, n, pool, slot))
                                batch.append((key, binary, n, app, lifecycle))
                        # Each app gets the same idle reaping window without holding a measurement lease.
                        time.sleep(22)
                        jobs = []
                        waiting = iter(batch)
                        entry = next(waiting, None)
                        room = 4 * (self.args.seconds + .5) + 14
                        while entry:
                            horizon = float("inf") if self.args.late_only else max(room, self.args.memory_ahead)
                            self.tail_memory(pending, horizon=horizon)
                            with self.measurement_batch() as lease_end:
                                while entry:
                                    now = time.monotonic()
                                    next_tail = min((done + 60 for done, *_ in pending), default=float("inf"))
                                    if min(lease_end, next_tail) - now < room:
                                        break
                                    key, binary, n, app, lifecycle = entry
                                    # A late memory retry needs the same workload on a fresh process.
                                    result, done = self.matrix_load(key, app, memory_retry=key in self.done["matrix"])
                                    if result is None:
                                        lifecycle.close()
                                        jobs.append((key, binary, n))
                                    elif not self.args.defer_memory_60 and key not in self.done["memory-60"]:
                                        pending.append((done, key, app, lifecycle))
                                    else:
                                        lifecycle.close()
                                    entry = next(waiting, None)
                                    if self.args.late_only:
                                        break
                        self.tail_memory(pending, horizon=float("inf"))
                        sampled = {j[0] for j in jobs}
                        if retry + 1 < self.args.memory_attempts:
                            jobs.extend((key, binary, n) for key, binary, n, _, _ in batch
                                        if key not in sampled and key not in self.done["memory-60"])

    def capacity(self):
        for mode, binary in (("mote-all", "new"), ("tokio-default", "tokio")):
            for r in range(1, self.args.rounds + 1):
                order = self.args.capacity_workers if r % 2 else self.args.capacity_workers[::-1]
                for _ in range(self.args.attempts):
                    if all(self.capacity_key(r, mode, n) in self.done["capacity"] for n in order):
                        break
                    with self.measurement_batch() as end:
                        for threads in order:
                            if end - time.monotonic() > 17:
                                self.capacity_sample(r, mode, binary, threads)

    def capacity_key(self, r, mode, threads):
        routes = self.args.capacity_routes
        return (r, mode, threads, *([] if len(routes) == len(PATHS) else routes))

    def capacity_sample(self, r, mode, binary, threads):
        routes = self.args.capacity_routes

        def run():
            with old.pinned_pg(PG_CPUS) as pg_pid, self.server(binary, APP_ALL, 16, 0) as app:
                plans = self.seed(app[3])
                data = {n: self.workload(app, pg_pid, PATHS[n], threads) for n in routes}
                return {"workloads": data, "postgres_plans": plans, "other_cpus": max(x["other_cpus"] for x in data.values()),
                        "invalid": any(x["invalid"] for x in data.values())}
        return self.series("capacity", self.capacity_key(r, mode, threads), run, attempts=1)

    def mixed(self):
        for name, binary in (("mote-whole", "new"), ("tokio-whole", "tokio")):
            self.runtime("mixed-cores", (1, name, 16), binary, len(MIXED_CPUS), 16, mixed=True)

    def report(self):
        columns = ("rps", "p50_us", "p99_us", "app_cpu_us", "pg_cpu_us", "app_instructions_per_request", "pg_instructions_per_request",
                   "app_region_cpu_us", "pg_region_cpu_us", "pg_cores", "generator_cpus")
        table = defaultdict(list)
        for phase in ("version", "matrix", "capacity", "mixed-cores", "clean-dev", "edit-dev"):
            for key, row in self.done[phase].items():
                group = key[1:3] if phase in ("matrix", "capacity", "mixed-cores") else key[1:]
                if phase == "capacity" and len(key) > 3:
                    group = (group[0] + " (" + "/".join(key[3:]) + " control)", group[1])
                if "workloads" in row:
                    for route, data in row["workloads"].items():
                        mem60 = self.done["memory-60"].get(key, {})
                        more = {}
                        if phase == "matrix":
                            more = {"private_idle_kib": row["idle"]["private_kib"], "private_10_kib": row["after_10"]["private_kib"]}
                            if mem60:
                                more["private_60_kib"] = mem60["private_kib"]
                        table[phase, *group, route].append({**data, **more, "private_load_kib": data["under_load"]["private_kib"]})
                else:
                    table[phase, *group, "-"].append(row)
        expected = {}
        report_phases = {"versions", "matrix", "capacity", "mixed"} if self.args.phase in ("report", "all") else {self.args.phase}
        if "versions" in report_phases:
            for stack in self.revisions:
                for route in PATHS:
                    expected["version", stack, route] = self.args.rounds
                for phase in ("clean-dev", "edit-dev"):
                    expected[phase, stack, "-"] = self.args.rounds
        if "matrix" in report_phases:
            for pool in self.args.pools:
                for stack in [*(name for name, _ in TARGETS), "tokio-1", "tokio-default"]:
                    for route in PATHS:
                        expected["matrix", stack, pool, route] = self.args.rounds * (2 if stack.startswith("tokio") else 1)
        if "mixed" in report_phases:
            for stack in ("mote-whole", "tokio-whole"):
                for route in PATHS:
                    expected["mixed-cores", stack, 16, route] = 1

        exported = []
        for key in sorted(expected.keys() | table.keys()):
            rows = table[key]
            metrics = {k: [r[k] for r in rows if k in r] for k in (*columns, "seconds", "private_idle_kib", "private_load_kib", "private_10_kib", "private_60_kib", "workers_observed",
                                                                               "generator_worker_peak")}
            values = {k: {"samples": len(v), "median": statistics.median(v), "min": min(v), "max": max(v)}
                      for k, v in metrics.items() if v}
            limits = Counter(row["limit"] for row in rows if "limit" in row)
            emit("summary", key=key, samples=len(rows), expected=expected.get(key), values=values, limits=dict(limits))
            if self.args.table:
                phase, stack, *setting, route = key
                if not rows:
                    primary = "seconds" if route == "-" else "rps"
                    values[primary] = {"samples": 0, "median": "", "min": "", "max": ""}
                if phase == "matrix" and "private_60_kib" not in values:
                    values["private_60_kib"] = {"samples": 0, "median": "", "min": "", "max": ""}
                for name, result in values.items():
                    exported.append((phase, stack, setting[0] if setting else "", route, name,
                                     *(result[k] for k in ("samples", "median", "min", "max")),
                                     expected.get(key, ""), ", ".join(f"{limit} ({n})" for limit, n in sorted(limits.items())) if name == "rps" else ""))
        if self.args.table:
            with self.args.table.open("w", newline="") as file:
                writer = csv.writer(file, lineterminator="\n")
                writer.writerow(("phase", "stack", "pool_or_generator_threads", "route", "metric", "samples", "median", "min", "max", "expected_samples", "observed_limits"))
                writer.writerows(exported)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--baseline", default="v0.3.2")
    p.add_argument("--mote-ref", default="v0.4.2")
    p.add_argument("--work", type=Path, default=ROOT / "target/scoreboard-v05")
    p.add_argument("--resume", type=Path, action="append", default=[])
    p.add_argument("--table", type=Path, help="write medians, ranges and sample counts as CSV")
    p.add_argument("--phase", choices=("prepare", "validate", "versions", "matrix", "capacity", "mixed", "all", "report"), default="all")
    p.add_argument("--rounds", type=int, default=5)
    p.add_argument("--attempts", type=int, default=12)
    p.add_argument("--memory-attempts", type=int, default=1)
    p.add_argument("--retry-late", action="store_true", help="replay matrix cells missing a valid 60-second reading")
    p.add_argument("--late-only", action="store_true", help="only replay matrix cells already measured for speed")
    p.add_argument("--defer-memory-60", action="store_true", help="leave delayed snapshots for a separate replay")
    p.add_argument("--memory-ahead", type=float, default=24, help="queue this many seconds before the 60-second snapshot")
    p.add_argument("--seconds", type=float, default=2)
    p.add_argument("--clients", type=int, default=128)
    p.add_argument("--generator-threads", type=int, default=len(LOAD_CPUS))
    p.add_argument("--pools", type=int, nargs="+", default=POOLS)
    p.add_argument("--capacity-workers", type=int, nargs=2, default=(8, 10))
    p.add_argument("--capacity-routes", choices=PATHS, nargs="+", default=tuple(PATHS))
    p.add_argument("--port", type=int, default=9680)
    p.add_argument("--queue-hours", type=float, default=8)
    p.add_argument("--trial", action="store_true")
    args = p.parse_args()
    if not (0 < args.seconds <= 4 and 0 < args.generator_threads <= len(LOAD_CPUS) and args.clients >= args.generator_threads):
        p.error(f"choose a bounded duration and no more than {len(LOAD_CPUS)} generator workers")
    if not 0 < args.memory_ahead <= 46:
        p.error("the 60-second snapshot may queue at most 46 seconds early")
    if args.defer_memory_60 and (args.late_only or args.retry_late):
        p.error("cannot defer delayed snapshots during a replay")
    if args.late_only:
        args.retry_late = True
    if len(set(args.capacity_workers)) != 2 or not all(0 < n <= args.clients for n in args.capacity_workers):
        p.error("choose different positive worker counts no larger than the client count")
    board = Board(args)
    if args.phase in ("all", "prepare"):
        board.prepare()
    emit("run", protocol=board.protocol, phase=args.phase, pools=args.pools, rounds=args.rounds,
         host=host() if args.phase != "report" else None, harness=board.commit("HEAD"),
         app_cpus=sorted(APP_CPUS), pg_cpus=sorted(PG_CPUS), load_cpus=sorted(LOAD_CPUS),
         mixed_app_cpus=sorted(MIXED_CPUS), target=RELEASE_TARGET, binaries=board.artifact_identity(),
         memory_60_deferred=args.defer_memory_60, late_only=args.late_only)
    if args.phase in ("all", "validate"):
        with old.lock("build", wait_until=board.deadline):
            board.parity()
            settings = old.database("SELECT name,setting,unit FROM pg_settings WHERE name IN "
                 "('server_version','max_connections','shared_buffers','work_mem','synchronous_commit','jit',"
                 "'max_worker_processes') ORDER BY name", "postgres")
            emit("postgres_settings", settings=settings.strip().splitlines())
    if args.phase in ("all", "versions"):
        board.versions()
    if args.phase in ("all", "matrix"):
        board.matrix()
    if args.phase in ("all", "capacity"):
        board.capacity()
    if args.phase in ("all", "mixed"):
        board.mixed()
    board.report()


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, old.stop_run)
    main()
