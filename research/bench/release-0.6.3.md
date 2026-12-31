# Mote 0.6.3 release qualification

Implementation: 20e29e9, based on 6fa35d5. Documentation and final progress test: 62bcbf3. No tag or push from this checkout.

## Correctness

The default and all-feature workspace runs, strict Clippy and the DB-backed slow new-app check passed. The PostgreSQL regression waits for an actual COMMIT behind a deferred trigger, disconnects the HTTP client, releases COMMIT and verifies the write's later SQL statement. For the SSE case, it also checks that repeated progress reports fail promptly after disconnect. A negative run that cancelled writes failed at the missing post-COMMIT step. The negative run that stopped cancelling reads failed waiting for the read future to be dropped. See the [workspace gates](20261231T190629Z-20e29e9-063-checks.txt), [final checks](20261231T190857Z-62bcbf3-063-checks-final.txt), [write negative control](20261231T190629Z-20e29e9-063-negative-write.txt) and [read negative control](20261231T190629Z-20e29e9-063-negative-read.txt).

A private Artifacts clone of 979949d with all Mote dependencies pinned to 62bcbf3 passed the socket-disconnect test: the committed asset row names the single legacy hard link. The deployment checkout was untouched. See the [integration test](20261231T190629Z-62bcbf3-063-artifacts.txt). Failed fixture setup runs (offline local fetch, mixed dependency versions, and missing explicit lab database URL) are saved separately.

## Three-version comparison

| Metric | 0.6.1 | 0.6.2 | 0.6.3 |
| --- | ---: | ---: | ---: |
| Default static musl binary, bytes | 983,048 | 987,240 | 988,360 |
| Clean dev build, median of two, ms | 1,497.5 | 1,479.0 | 1,468.5 |
| Edit rebuild, median of ten, ms | 101.0 | 99.0 | 102.5 |
| Instrumented edit rebuild, median of four, ms | 124.676 | 126.508 | 125.317 |
| Instrumented edit, median user instructions, M | 444.449 | 445.941 | 446.139 |
| Clean native release build, median of two, ms | 3,844.5 | 3,897.5 | 3,777.5 |
| Idle Anonymous after 10 s, median of two, KiB | 70 | 80 | 78 |
| Allocations per single read and list | 0 | 0 | 0 |
| Health instructions/request, median of four | 8,893.0 | 8,893.0 | 8,880.0 |
| Single read instructions/request | 16,910.2 | 16,911.3 | 16,871.1 |
| List instructions/request | 88,345.2 | 88,348.1 | 88,307.2 |
| Durable write instructions/request | 19,173.1 | 19,151.3 | 19,122.8 |
| MCP tools/list instructions/request | 291,678.3 | 290,498.9 | 290,541.6 |

Static baselines were reused from the [0.6.2 qualification](release-0.6.2.md); all timing and memory runs exercised the three binaries in this round. The default binary grows 1,120 B over 0.6.2 but stays below budget. The read-only static layout is the same size as 0.6.2. The stock edit medians straddle the budget and ranges overlap, while the paired instrumented edit median improves over 0.6.2 and executes slightly more instructions. The clean dev budget remains unmet. The idle Anonymous sample is too small to treat the 0.6.1 delta as a regression or to rule one out. Ordinary routes used fewer instructions; MCP list changed by +0.015% against 0.6.2.

Raw logs: [static](20261231T190629Z-20e29e9-063-static.txt), [ro static](20261231T190857Z-20e29e9-063-static-ro.txt), [memory and allocations](20261231T190749Z-20e29e9-063-memory.txt), [server instructions](20261231T190629Z-20e29e9-063-server.txt), [MCP instructions](20261231T190629Z-20e29e9-063-mcp.txt), [instrumented dev](20261231T190629Z-20e29e9-063-dev.txt). The six stock build logs are the matching 063-clean files.

| Stock speed and density runs | 0.6.1 | 0.6.2 | 0.6.3 |
| --- | ---: | ---: | ---: |
| Health requests/s | 240,058 | 223,443 | 238,737 |
| Single reads/s | 29,595 | 96,275 | 101,212 |
| Lists/s | 43,969 | 52,479 | 45,466 |
| Waiting HTTP connection delta, KiB per connection | 0.288 | 0.232 | 0.248 |
| Idle density, read-only static layout, KiB per app, median of two | 157.35 | 161.25 | 153.40 |

Candidate throughput clears the three absolute floors. The single stock list sample is 13.4% below 0.6.2, despite slightly fewer instructions/request in the alternating run. The stock speed runs were sequential on a shared machine and the database connection counts differed (other benchmark traffic was active); they do not establish non-regression. At 500 waiting connections the candidate uses 8 KiB more than 0.6.2 in this sample but less than 0.6.1; all three are below budget. The alternating read-only density sample was better than both baselines at the stock settling time. See [0.6.1 speed](20261231T191053Z-20e29e9-063-speed-base.txt), [0.6.2 speed](20261231T191053Z-20e29e9-063-speed-final.txt), [candidate speed](20261231T191053Z-20e29e9-063-speed-candidate.txt), and the six matching 063-density logs.

The complete torture suite passed all 112 checks, including files and OAuth ([raw output](20261231T191131Z-20e29e9-063-torture-full.txt)). In the standalone live sample, the versions used 0.864, 0.868 and 0.872 KiB of extra private dirty memory per live client, respectively, and recovered to 52, 56 and 52 KiB. Candidate publish delivery was slower in this sample (17.7–38.5 ms versus 6.0–12.4 ms); all sample orders were the same and load changed during the run, so the difference is not attributed to the change. The +4 KiB total versus 0.6.2 is one page; it does not demonstrate a repeatable increase. This sample is distinct from the project’s established live-budget measurement and does not reset that baseline. See the [raw live run](20261231T191131Z-20e29e9-063-live.txt).

A reversed throughput repeat reset and vacuumed the database to the same 200 notes before each binary, with the same client count, durations, and CPU pinning as the stock speed route probes. Medians (0.6.1 / 0.6.2 / candidate): health 239,349 / 240,966 / 239,974; single read 100,379 / 101,075 / 100,286; list 57,462 / 54,211 / 57,754 requests/s. The initial list deficit did not repeat. Candidate health and read were within 1% of both baselines and all candidate samples cleared the floors. [Raw repeat](20261231T191247Z-20e29e9-063-speed-repeat.txt). This supports no material speed regression, not a strict zero-delta claim for every memory and timing measurement.
