#!/usr/bin/env python3
"""Replay the scoreboard's pool-16 write-only pair, on one app CPU.

Build the locked release fixtures and load generator as in compare/v05.md.
Put compare-mote, compare-tokio and load in WORK/bins. Run with the machine
queue available and TMPDIR pointing to local scratch storage.
"""
import argparse
import contextlib
import os
import runpy
import signal
import subprocess
import time
from pathlib import Path


# The parent scoreboard only accepts its own database prefix. This replay
# overrides database selection entirely; both apps use the same dedicated DB.
os.environ["MOTE_DB"] = "lane_scoreboard_write_replay"
board = runpy.run_path(Path(__file__).with_name("scoreboard-v05.py"))
old = board["old"]
old.DB = DB = "lane_write_cost"


WAITS = Path(__file__).with_name("write-cost-waits.sql").read_text()
WAL_IO = """
SELECT object, sum(writes), sum(fsyncs), sum(write_bytes)
FROM pg_stat_activity a CROSS JOIN LATERAL pg_stat_get_backend_io(a.pid) io
WHERE a.datname = current_database() AND a.pid <> pg_backend_pid() AND io.object = 'wal'
GROUP BY object;
"""


@contextlib.contextmanager
def wait_sample():
    cmd = ["podman", "exec", "-e", "PGPASSWORD=lab", old.PG_CONTAINER, "psql", "-qAtX",
           "-v", "ON_ERROR_STOP=1", "-h", old.PG_HOST, "-p", old.PG_PORT, "-U", "postgres",
           "-d", DB, "-c", WAITS]
    with subprocess.Popen(cmd, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as job:
        try:
            yield job
        finally:
            if job.poll() is None:
                job.kill()


@contextlib.contextmanager
def asynchronous_commit(enabled):
    if not enabled:
        yield
        return
    existing = old.database("SELECT unnest(s.setconfig) FROM pg_db_role_setting s "
                            "JOIN pg_database d ON d.oid = s.setdatabase "
                            "WHERE d.datname = current_database()", DB)
    if any(line.startswith("synchronous_commit=") for line in existing.splitlines()):
        raise RuntimeError("the dedicated database already has a synchronous_commit override")
    old.database(f"ALTER DATABASE {DB} SET synchronous_commit = off", DB)
    try:
        yield
    finally:
        old.database(f"ALTER DATABASE {DB} RESET synchronous_commit", DB)


class WriteBoard(board["Board"]):
    def db(self, slot):
        return DB


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--work", type=Path, default=Path("target/write-cost"))
    p.add_argument("--mote-ref", default="28d54bb", help="revision used to build compare-mote")
    p.add_argument("--port", type=int, default=18770)
    p.add_argument("--first-round", type=int, default=1)
    p.add_argument("--rounds", type=int, default=5)
    p.add_argument("--waits", action="store_true", help="diagnostic: sample dedicated PostgreSQL backend waits and WAL I/O")
    p.add_argument("--async-commit", action="store_true", help="diagnostic only: disable the wait for durable commit")
    args = p.parse_args()
    if args.async_commit and not args.waits:
        p.error("--async-commit requires --waits")
    signal.signal(signal.SIGTERM, old.stop_run)
    args.baseline = args.mote_ref
    args.resume = []
    args.trial = args.waits
    args.queue_hours = .25
    args.seconds = 2
    args.clients = 128
    args.generator_threads = 10
    with asynchronous_commit(args.async_commit):
        replay_writes(args)


def replay_writes(args):
    cls = WriteBoard
    # Keep PostgreSQL and load on the scoreboard's original performance-core
    # sets; restrict both apps to the same single logical performance CPU.
    ns = cls.workload.__globals__
    ns["APP_CPUS"] = {0}
    ns["PLACEMENT"] = "write-only-app-cpu0" + ("-async-commit" if args.async_commit else "")
    replay = cls(args)
    emit = board["emit"]
    binaries = ("compare-mote", "compare-tokio")
    emit("write_replay", protocol=replay.protocol, artifacts=replay.artifact_identity(), host=board["host"](),
         app_cpus=[0], pg_cpus=sorted(board["PG_CPUS"]), load_cpus=sorted(board["LOAD_CPUS"]), pool=16,
         settings=old.database("SHOW synchronous_commit; SHOW fsync; SHOW wal_sync_method;", DB).splitlines())
    for r in range(args.first_round, args.first_round + args.rounds):
        order = binaries if r % 2 else binaries[::-1]
        for attempt in range(1, 9):
            with contextlib.ExitStack() as servers:
                with old.lock("build", wait_until=replay.deadline):
                    running = {name: servers.enter_context(contextlib.ExitStack()) for name in order}
                    apps = {name: running[name].enter_context(replay.server(name, 1, 16, slot))
                            for slot, name in enumerate(order)}
                time.sleep(old.IDLE_SECONDS)
                valid = []
                with replay.measurement_batch():
                    for name in order:
                        def measure():
                            app = apps[name]
                            with old.pinned_pg(board["PG_CPUS"]) as postgres:
                                plans = replay.seed(DB)
                                sampler = wait_sample() if args.waits else contextlib.nullcontext()
                                with sampler as job:
                                    row = replay.workload(app, postgres, board["PATHS"]["write"], args.generator_threads)
                                    if job is not None:
                                        out, err = job.communicate(timeout=3)
                                        if job.returncode:
                                            raise RuntimeError(f"PostgreSQL wait sampler: {err.strip()}")
                                        row["postgres_wait_samples"] = {key: int(n) for key, n in
                                                                        (line.split("|") for line in out.splitlines())}
                                        row["postgres_wal_io"] = old.database(WAL_IO, DB).splitlines()
                                row["postgres_plans"] = plans
                                row["pg_connections"] = replay.connections(DB)
                                # The next app is still idle; any earlier app has stopped.
                                row["invalid"] |= row["pg_connections"] > 16
                                return row

                        valid.append(replay.series("write-only", [r, attempt, name], measure,
                                                   attempts=1, use_cache=False) is not None)
                        # One database is shared by the sequential samples, so close
                        # this app's pool before counting the next app's connections.
                        running[name].close()
                emit("write_pair", round=r, attempt=attempt, accepted=all(valid), host=board["host"]())
            if all(valid):
                break
        else:
            raise SystemExit(f"round {r}: no valid pair")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        raise SystemExit("write replay interrupted") from None
