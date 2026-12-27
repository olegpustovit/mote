"""Whole-machine CPU checks for timing benchmarks."""
import os
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

QUIET_CORES = 2
QUIET_WAIT = 3600
PROBE_SECONDS = 1
RETRY_SECONDS = 2


def busy_cores(seconds=PROBE_SECONDS):
    # Match the study's measure.busy_cores: exclude idle and iowait.
    def used():
        fields = list(map(int, Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]))
        return sum(fields) - fields[3] - fields[4]

    before, begin = used(), time.monotonic()
    time.sleep(seconds)
    return (used() - before) / os.sysconf("SC_CLK_TCK") / (time.monotonic() - begin)


class QuietTimeout(TimeoutError):
    def __init__(self):
        super().__init__(f"quiet-host wait budget exhausted (requires at most {QUIET_CORES} busy cores)")


class QuietGuard:
    """Share a wait budget across the run and probe around each sample."""

    def __init__(self, budget=QUIET_WAIT):
        self.remaining = budget

    def _before(self, lease, acquire, on_busy):
        deadline = time.monotonic() + self.remaining
        try:
            while time.monotonic() < deadline - PROBE_SECONDS:
                lease.enter_context(acquire(deadline - PROBE_SECONDS))
                before = busy_cores()
                if before <= QUIET_CORES and time.monotonic() <= deadline:
                    return before
                lease.close()
                if before > QUIET_CORES:
                    on_busy(before)
                delay = min(RETRY_SECONDS, deadline - time.monotonic() - PROBE_SECONDS)
                if delay <= 0:
                    break
                time.sleep(delay)
            raise QuietTimeout()
        finally:
            self.remaining = max(0, deadline - time.monotonic())

    @contextmanager
    def sample(self, acquire, on_busy):
        """Acquire accepts an absolute monotonic deadline for obtaining the lease."""
        with ExitStack() as lease:
            audit = {"quiet_before_cores": self._before(lease, acquire, on_busy)}
            try:
                yield audit
            finally:
                audit["quiet_after_cores"] = busy_cores()
