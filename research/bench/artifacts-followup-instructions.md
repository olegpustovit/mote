# First-parent migrations and performance verification

Compared v0.6.0 (2325688) with c7ddfeb. The first-parent lookup on the real Artifacts path selects merge 68f4216 rather than side-branch commit a679c0a. The synthetic merge test failed before the change, then passed; linear history still selected the original addition's parent. [CLI checks](20261231T134401Z-c7ddfeb-cli-history-checks.txt).

## Server instructions

Eight alternating pairs. Same stock-static musl build profile, stock request logging, PostgreSQL fixture and counts for both binaries. Before every process: truncate, insert 200 identical rows, vacuum/analyze. On a warmed persistent connection, validate each reply status. Count perf stat instructions:u on the server PID only, pinned to one P-core, with acknowledged enable/disable. The generator and PostgreSQL are excluded. P-core event coverage was 100%. Load before and after each sample is in the [raw output](20261231T134347Z-c7ddfeb-server-instructions.txt). [Both static builds and the initial failed attachment](20261231T134303Z-c7ddfeb-perf-attach-failed.txt), [corrected probe](20261231T134333Z-c7ddfeb-perf-probe.txt).

| Route | Requests/sample | v0.6.0 instructions/request, median [min–max] | Candidate, median [min–max] | Median change |
| --- | ---: | ---: | ---: | ---: |
| Health | 12,000 | 8,893.05 [8,893.01–8,893.07] | 8,893.05 [8,893.00–8,894.27] | +0.0001% |
| Single read | 4,000 | 16,910.05 [16,868.24–16,911.84] | 16,911.05 [16,910.09–16,912.77] | +0.0059% |
| List | 4,000 | 88,345.07 [88,318.58–88,348.93] | 88,346.66 [88,345.08–88,353.40] | +0.0018% |
| Write | 320 | 18,812.61 [17,282.31–19,190.60] | 18,747.51 [18,079.38–19,152.78] | −0.3461% |

No route increased by 1% in median instructions. The write samples are less stable than reads: paired differences range from −5.01% to +10.82%, with a median of +0.56%. The largest gap pairs a baseline at the bottom of its range with a candidate near the top of an overlapping range. These are whole-server counts: work can vary with PostgreSQL completion/wakeups and request logging. No single cause for the write spread was isolated.

## Dev edit

Eight alternating pairs after separate warm builds. Each edit toggled the Notes SQL list limit; both snapshots used the same repository linker wrapper, lld 23.1.8, Cargo jobs, and P-core affinity. Perf counted Cargo and children. The [raw output](20261231T134320Z-c7ddfeb-dev-instructions.txt) gives load alongside each timed build.

| Metric | v0.6.0 median [min–max] | Candidate median [min–max] | Median change |
| --- | ---: | ---: | ---: |
| Wall time | 118.42 [114.19–121.96] ms | 118.29 [115.44–120.91] ms | −0.11% |
| Userspace instructions | 443.571 [443.339–444.155] million | 444.160 [443.938–445.026] million | +0.133% |

The earlier 161 vs 508 ms result did not reproduce in this alternating comparison.

## Quiet throughput: partial result, reverse-order repeat still open

The host admitted one baseline/candidate pair after two consecutive one-second probes at or below two busy host cores. Both passed all three throughput floors. The reverse-order pair was not completed before the runner deadline; no busy run was substituted. Load below is the one-minute average at result delivery (raw also records the five- and fifteen-minute averages and busy-core admission probes).

| Route | v0.6.0 req/s (load) | Candidate req/s (load) |
| --- | ---: | ---: |
| Health | 240,470 (10.68) | 218,529 (6.59) |
| Single read | 101,660 (9.82) | 100,366 (6.59) |
| List | 52,033 (9.82) | 56,655 (6.46) |

[Partial raw run](20261231T134428Z-c7ddfeb-quiet-speed-partial.txt).
