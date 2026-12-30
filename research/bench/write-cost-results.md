# Single-core write replay at 28d54bb

The release scoreboard's one-loop/one-worker comparison used an app affinity of CPUs 0–7. This replay measures the same write fixture with both apps restricted to logical performance CPU 0, PostgreSQL on performance CPUs 8–13 and the generator on CPUs 14–23. Both fixtures are locked GNU/glibc release builds from 28d54bb. The replay uses 128 closed-loop HTTP connections, 200 ms warmup, a two-second measured window, a pool cap of 16, an identical analyzed seed and a fresh app for each sample. It uses the scoreboard's quiet-host, affinity, response-error and hardware-counter checks. A pair counts only if both samples pass. Odd rounds run mote first; even rounds run Tokio first.

| Write row | mote requests/s, median (min–max) | Tokio requests/s, median (min–max) |
| --- | ---: | ---: |
| Published scoreboard, v0.4.2 | 5,063 (4,960–5,112), n=5 | 5,372.5 (5,192–6,208), n=10 |
| Write-only replay, 28d54bb | 5,958 (5,752–6,088), n=7 | 6,404 (5,468–6,482), n=7 |

Replay pairs in round order (mote / Tokio): 5,954 / 6,444; 6,067 / 6,482; 5,958 / 6,399; 5,836 / 6,126; 5,752 / 5,468; 5,993 / 6,404; 6,088 / 6,478. The ranges overlap, but mote was slower in six of seven pairs and the median paired deficit was 6.4% (from 7.6% slower to 5.2% faster). The deficit is reproducible in this replay, not an invariant of every run. Compare the within-replay pairs, not the absolute difference from the published four-route sweep.

Application process CPU did not saturate: median usage was 0.12 core for mote and 0.27 core for Tokio. All accepted samples had 16 PostgreSQL connections and no HTTP errors. Inspection of the clients shows both send one Bind/Execute/Sync exchange on a prepared-cache hit (SQLx also sends Close Portal in that exchange); both wait for ReadyForQuery before returning the connection. More warm PostgreSQL round trips and application CPU saturation therefore do not explain this result. The CPU totals alone do not distinguish pool handoff delays, scheduler wake timing or PostgreSQL commit grouping.

Raw logs: [published scoreboard](20261228T020500Z-4b026c5-scoreboard-v05-isolated-pools.txt), [rounds 1–5](20261230T162315Z-28d54bb-write-cost.txt), [rounds 6–7 and the disturbed round 8](20261230T162837Z-28d54bb-write-cost.txt). The [initial attempt](20261230T161306Z-28d54bb-write-cost.txt) produced no valid pairs: the first app's pool was still open when the second sample counted connections against the same dedicated database. The harness now closes each measured app before the next sample. No production code was changed.
