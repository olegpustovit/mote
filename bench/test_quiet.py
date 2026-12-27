import io
import sys
import tempfile
import time
import unittest
from contextlib import ExitStack, contextmanager, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import quiet
import scoreboard


class QuietGuardTests(unittest.TestCase):
    def test_busy_cores_matches_study_accounting(self):
        stat = ["cpu 100 20 30 400 50 6 7 8 20 2\ncpu0", "cpu 220 30 70 470 80 11 17 23 200 30\ncpu0"]
        clock = Mock(monotonic=Mock(side_effect=[100, 102]))
        with (patch.object(quiet, "time", clock), patch.object(Path, "read_text", side_effect=stat),
              patch.object(quiet.os, "sysconf", return_value=100)):
            self.assertEqual(quiet.busy_cores(), 1)
        clock.sleep.assert_called_once_with(1)

    def test_busy_host_releases_lease_before_retry_and_checks_after_shutdown(self):
        now = 100
        held = running = False
        events = []
        readings = iter([14, 2, 4])

        @contextmanager
        def lock(deadline):
            nonlocal held
            self.assertFalse(held)
            self.assertEqual(deadline, 199)
            held = True
            events.append("lock")
            try:
                yield
            finally:
                held = False
                events.append("release")

        def probe():
            nonlocal now
            self.assertTrue(held)
            self.assertFalse(running)
            now += 1
            return next(readings)

        def sleep(seconds):
            nonlocal now
            self.assertFalse(held)
            events.append("wait")
            now += seconds

        def log(cores):
            self.assertFalse(held)
            events.append(cores)

        guard = quiet.QuietGuard(budget=100)
        with (patch.object(quiet, "time", SimpleNamespace(monotonic=lambda: now, sleep=sleep)),
              patch.object(quiet, "busy_cores", probe)):
            with guard.sample(lock, log) as audit:
                running = True
                events.append("sample")
                now += 40
                running = False
        self.assertEqual(guard.remaining, 96)
        self.assertEqual(events, ["lock", "release", 14, "wait", "lock", "sample", "release"])
        self.assertEqual(audit, {"quiet_before_cores": 2, "quiet_after_cores": 4})

    def test_lock_queue_timeout_is_charged_to_the_shared_budget(self):
        guard = quiet.QuietGuard(budget=3)
        now = 100

        def denied(deadline):
            nonlocal now
            self.assertEqual(deadline, 102)
            now = deadline
            raise quiet.QuietTimeout()

        lock, busy = Mock(side_effect=denied), Mock()
        with patch.object(quiet, "time", SimpleNamespace(monotonic=lambda: now)):
            for _ in range(2):
                with self.assertRaisesRegex(quiet.QuietTimeout, "wait budget exhausted"):
                    with guard.sample(lock, busy):
                        self.fail("sample started without a quiet lease")
        lock.assert_called_once_with(102)
        busy.assert_not_called()


class ScoreboardQuietTests(unittest.TestCase):
    def test_waiting_machine_wrapper_is_stopped_on_timeout(self):
        with tempfile.TemporaryDirectory() as work:
            machine = Path(work) / "machine"
            machine.write_text("#!/bin/sh\nexec sleep 30\n")
            machine.chmod(0o755)
            with patch.object(scoreboard, "MACHINE", machine.parent):
                with self.assertRaises(quiet.QuietTimeout):
                    with scoreboard.lock(wait_until=time.monotonic() + 0.05):
                        self.fail("lock acquired without a handshake")

    def run_trial(self, *, busy=False, expired=False, repeat=False):
        rows, modes = [], []

        @contextmanager
        def lock(mode="measure", *, wait_until=None):
            modes.append(mode)
            if wait_until is not None:
                self.assertEqual(mode, "measure")
            yield

        def runtime(_app, _threads, phase, *_args, **_kwargs):
            return {"other_cpus": 0, **dict.fromkeys(scoreboard.METRICS[phase], 100)}

        def initialize(apps, output, _loops):
            for app in apps:
                (output / app).write_bytes(b"stub")

        report = io.StringIO()
        readings = iter(([2, 4, 2, 1] + [2, 1] * 1000) if repeat else [2, 4] * 200)
        with tempfile.TemporaryDirectory() as work, ExitStack() as stack, redirect_stdout(report):
            argv = ["scoreboard.py"] + ([] if repeat else ["--trial"]) + (["--busy-trial"] if busy else [])
            stack.enter_context(patch.object(sys, "argv", argv))
            stack.enter_context(patch.object(quiet, "busy_cores", side_effect=lambda: next(readings)))
            for name, value in {
                "emit": rows.append, "lock": lock, "runtime": runtime, "SCRATCH": Path(work),
                "initialize": initialize, "system": Mock(), "elapsed": Mock(return_value={"other_cpus": 0}),
                "read": Mock(return_value="0 0 0"), "command": Mock(return_value="123abc"),
                "QuietGuard": Mock(return_value=quiet.QuietGuard(budget=0 if expired else 3600)),
            }.items():
                stack.enter_context(patch.object(scoreboard, name, value))

            def copy_sources(target):
                shared = target / "bench/compare/common.rs"
                shared.parent.mkdir(parents=True)
                shared.write_text("LIMIT 20")

            stack.enter_context(patch.object(scoreboard, "copy_sources", copy_sources))
            stack.enter_context(patch.object(scoreboard, "cargo", return_value="stub v1.0"))
            stack.enter_context(patch.object(scoreboard.signal, "signal"))
            self.assertEqual(scoreboard.main(), expired)
        return rows, modes, report.getvalue()

    def test_only_speed_and_timing_rows_have_quiet_probes(self):
        rows, modes, report = self.run_trial()
        checked = {*scoreboard.GUARDED_PHASES, "clean-dev", "edit-dev", "suite"}
        self.assertEqual(set(modes), {"measure"})
        for row in (r for r in rows if r["type"] == "run"):
            probed = row["phase"] in checked
            self.assertEqual(row.get("quiet_before_cores"), 2 if probed else None)
            self.assertEqual(row.get("quiet_after_cores"), 4 if probed else None)
            self.assertEqual(row["disturbed"], probed)
        self.assertEqual(rows[-1]["incomplete"], [])
        self.assertRegex(report, r"mote\s+1\s+throughput\s+health\s+rps\s+0\s+2\s+0\s+no undisturbed sample")
        for app in ("tokio-glibc", "tokio-mimalloc"):
            for phase in scoreboard.MEMORY_PHASES:
                self.assertTrue(any(r.get("phase") == phase and r.get("threads") == 4 and
                                    r.get("app") == app and "pg_connections" in r for r in rows))

    def test_disturbed_attempt_retries_and_is_excluded_from_statistics(self):
        rows, _, report = self.run_trial(repeat=True)
        first, after_first, *_ = runs = [r for r in rows if r["type"] == "run"]
        key = ("round", "app", "threads", "phase", "workload")
        retry = next(r for r in runs if r["attempt"] == 2)
        self.assertNotEqual(first["app"], after_first["app"])
        self.assertEqual([first[k] for k in key], [retry[k] for k in key])
        self.assertEqual((first["attempt"], retry["attempt"]), (1, 2))
        self.assertTrue(first["disturbed"])
        self.assertFalse(retry["disturbed"])
        n = 10 if first["app"] == "mote" else 5
        self.assertRegex(report, rf"{first['app']}\s+1\s+throughput\s+{first['workload']}\s+rps\s+{n}\s+1\s+0\s+100\.000")

    def test_timeout_keeps_cells_empty_and_runs_unaffected_rows(self):
        rows, _, report = self.run_trial(expired=True)
        skipped = [r for r in rows if r["type"] == "skipped"]
        self.assertTrue(any("quiet-host wait budget exhausted" in r["reason"] for r in skipped))
        self.assertTrue(any(r["phase"] == "mixed" and "no matched throughput rate" in r["reason"] for r in skipped))
        self.assertEqual({r["phase"] for r in rows if r["type"] == "run"},
                         {*scoreboard.MEMORY_PHASES, "artifacts"})
        self.assertRegex(report, r"mote\s+1\s+throughput\s+health\s+rps\s+0\s+0\s+0\s+quiet-host wait budget exhausted")

    def test_rate_and_database_limit_thresholds(self):
        self.assertEqual(scoreboard.rate_status(99, 100), (99, False))
        self.assertEqual(scoreboard.rate_status(98, 100), (98, True))
        self.assertEqual(scoreboard.throughput_limit("list", 4, 3.8, 7.3, 3.8), "database-bound")
        self.assertEqual(scoreboard.throughput_limit("health", 4, 3.8, 7.3, 3.8), "generator busy")

    def test_busy_trial_uses_shared_lock_without_quiet_probes(self):
        rows, modes, _ = self.run_trial(busy=True)
        self.assertEqual(set(modes), {"build"})
        for row in (r for r in rows if r["type"] == "run"):
            self.assertTrue(row["disturbed"])
            self.assertNotIn("quiet_before_cores", row)
