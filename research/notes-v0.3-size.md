# Notes size before v0.3.0

The builds use Rust 1.100.1, x86-64 musl, `MOTE_SMALL_STD=1`, the read-only ELF layout, and release LTO with unwinding enabled. Each source snapshot was rebuilt with the same linker script, with a linker map and an unstripped copy for attribution. The [raw history](bench/20261226T173413Z-30a50c9-v03-history-clean.txt) includes the section totals and individual symbols. The first archival comparison accidentally reused Cargo outputs across snapshots with preserved mtimes. Its logs are retained and excluded from the comparison here.

## Where the file grew

| Revision | Stripped bytes | Change | What moved |
| --- | ---: | ---: | --- |
| `3fee2e6` | 452,416 | | Near the original 0.45 MB figure |
| `b26c593` | 501,728 | +49,312 | Range contains the Notes MCP routes and per-runtime waking. Notes gained 10,810 named text bytes, mote-pg 15,150, and mote-mcp 7,533. |
| `01c4876` | 522,208 | +20,480 | Hostile-input review. Notes gained 6,206 named text bytes, mote 2,876, and mote-mcp 1,765. |
| v0.1.0 | 522,208 | 0 | Pool reaping and retrieval changed within the same file footprint. |
| `13bcd27` | 538,656 | +16,448 | Upload/relay and second review merge. Core mote gained 16,321 named text bytes. |
| v0.2.0 | 538,688 | +32 | Remaining merges up to the tag. |
| `f55e1ca` | 538,688 | 0 | MCP catalog merge grew `.text` by 1,296 bytes inside the same file layout. |
| `b404523` | 538,688 | 0 | OAuth server and sealed secrets merge produced a byte-identical default Notes ELF. |
| `6eed865` | 546,880 | +8,192 | Rollback-safe migrations grew `.text` by 6,448 bytes. |
| `adccb42` | 538,688 | −8,192 | Removing legacy mark backfill reversed the file growth. |
| `6817022` | 538,688 | 0 | Bind before ready. Changes fit inside the same file layout. |
| `5e99c0c` | 522,304 | −16,384 | Share the query state machine across row callbacks. |

From the old baseline to `6817022`, the file grew 86,272 bytes. `.text` grew 67,456, `.rodata` grew 7,040, and the two `.eh_frame` sections grew 8,992 together. The Brotli React asset stayed at 57,026 bytes. Section lengths and on-disk bytes differ because of alignment, headers, and sections without file contents.

| Sized text symbols | `3fee2e6` | v0.1.0 | v0.2.0 | Baseline `6817022` | Shared query `5e99c0c` |
| --- | ---: | ---: | ---: | ---: | ---: |
| Notes | 61,930 | 78,849 | 79,110 | 79,685 | 71,798 |
| mote | 30,400 | 33,671 | 49,973 | 49,834 | 50,196 |
| mote-pg | 24,326 | 42,022 | 40,766 | 41,855 | 30,699 |
| mote-mcp | 0 | 9,298 | 9,238 | 9,408 | 9,408 |
| core + std + alloc | 68,022 | 73,203 | 69,218 | 69,698 | 69,652 |
| Native and remaining symbols | 110,301 | 111,953 | 111,953 | 111,953 | 111,953 |

Crate attribution uses the named symbols and counts same-address aliases once. With full LTO, inlined code is counted under the caller and some code has no sized symbol. For example, the first range gained about 8 KB each in `notes::mcp::export` and `notes::route`, and moved migration code from `notes::main` into a 14 KB `mote_pg::schema::migrate` symbol. The review made MCP argument checks visible at 2,541 bytes and grew the HTTP connection loop by 899 bytes. The next merge grew the shared HTTP send loop by 2,319 bytes, the connection loop by 1,637, the reject path by 942, and added 2,228 bytes to enqueue and run bounded blocking work. These are size measurements for whole merge ranges, with symbol differences showing which functions changed.

## What Notes pays for

Default Notes builds the three engine crates and the app. It has a real MCP endpoint and database migration, so their shared validation and error paths remain. The catalog merge is a small example of an unused feature that still has some shared cost. The profile shows another 324 bytes of catalog drop glue and 117 in capability emission. The resource-serving body is reached only through a function pointer installed by an app that registers resources or skills. OAuth, TLS, file/multipart helpers, upload handlers, and PostgreSQL LISTEN/jobs are outside the default Notes feature graph. The shared HTTP paths still include the review's connection, cancellation, memory, and rejection handling. Disabling an optional crate does not bypass those checks.

The shared query worker has a single 4,870-byte poll body. The optimized route, MCP exporter and list serializer shrink by 7,821, 4,173 and 3,922 bytes respectively. Some migration code moved back into the app's startup future. Overall `.text` dropped by 18,720 bytes while unwind sections grew by 1,176. The public query API and callback's borrowed rows stay the same, and the callback lives in the caller's future without a box.

## Read allocation and throughput

The [interleaved comparison](bench/20261226T180004Z-68deaf6-v03-qualification-retry.txt) ran the same seeded database in baseline, candidate, candidate, baseline order. The direct baseline build and the historical snapshot had the same SHA-256. Both counted variants reported zero allocations over 4,000 successful warmed single-note reads and zero over 4,000 successful warmed list reads. That measurement excludes start-up and cold statement preparation.

| Read check | Baseline | Candidate | Floor |
| --- | ---: | ---: | ---: |
| Health requests/s | 33,740–44,460 | 29,395–31,806 | 180,000 |
| Single-note requests/s | 19,093–19,983 | 19,754–19,803 | 75,000 |
| List requests/s | 10,210–14,114 | 10,927–12,568 | 43,000 |

Every run missed every floor, including the stock build. There were no HTTP errors in those three endpoints. The one-minute load was about 59–71 around these runs. The read ranges overlap, and health was slower in both candidate runs. This sample cannot establish the cause of the health difference or throughput parity. No floor was changed.

## A quiet minute

The [density and tracing run](bench/20261226T180538Z-d4cd680-v03-memory-retry.txt) used 40 separate Notes binaries, one list request and one asset request per process, and 60 seconds with no traffic. All 80 requests and all 40 apps survived each run. The separate traced process used the same requests. The density number is the script's anonymous + kernel + socket total divided by 40. It includes a small contribution from the cgroup's launcher and its fixed overhead.

| Build | Before traffic | Just after traffic | After 60 s | Anonymous | Page tables | Slab | Kernel stack |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 6817022 | 152.5 | 179.1 | 138.1 | 44.2 | 44.4 | 33.1 | 16.0 |
| 6817022 plus lane/spare | 150.8 | 177.9 | 134.3 | 41.3 | 43.7 | 32.9 | 16.0 |
| Same with shared query | 151.4 | 172.8 | 134.6 | 41.8 | 43.9 | 32.4 | 16.0 |

All values are KiB per app. The remaining quiet cgroup charge is about 0.4–0.5 KiB per app in other kernel accounting. Socket memory was zero at the quiet sample. The separate run at the original 10-second default recorded 155.8 KiB for 6817022. That boundary coincides with the pool's default 10-second timeout, so the 60-second run distinguishes the quiet floor from in-flight cleanup. The sampling duration remains configurable and the default is unchanged.

All three traces had 8 KiB of dirty writable ELF and BSS, a 4 KiB allocator page in the brk heap, and a 4 KiB startup TLS mapping. The anonymous allocations in the allocator mappings were 20 KiB at startup, 44 after the HTTP requests, and 8 after the minute. The syscall trace shows the 16 KiB request mapping and the 28 KiB and 4 KiB allocations around the database connection being unmapped. The sample loses the PostgreSQL descriptor and keeps the listener, epoll, eventfd and signalfd. Text, the read-only segment, and vDSO were file-backed or clean, and the alternate signal stack had no resident pages.

The main user stack was 12, 16 and 16 KiB across the three points in 6817022. With the spare work alone it was 12, 16 and 12 KiB, and with both changes it was 16, 20 and 16 KiB. The trace shows stack advice hitting an unmapped part of the range and returning ENOMEM, while the sampled stack still loses a resident page. Page tables remained about 44 KiB per app across the group. A single process can vary with address layout. The 0.3 KiB difference between spare alone and combined is one sample and does not establish an idle-memory change due to the query patch.

## Current dev after the slot and stack merge

The fresh static builds of dev `303a13b` and the query candidate on top of it (`bc80d5d`) were 542,784 and 522,304 bytes. The change saves 20 KiB of file space and 18,720 bytes of `.text`. The two builds were redone after the merge, and their hashes differed from the earlier lane/spare artifacts, so each also got a fresh 60-second density run.

| Current build | Idle KiB/app | Anonymous | Page tables | Slab | Kernel stack | Other kernel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Dev `303a13b` | 135.0 | 41.4 | 44.1 | 33.0 | 16.0 | 0.5 |
| Dev plus shared query | 134.3 | 41.9 | 43.4 | 32.45 | 16.0 | 0.55 |

No socket memory remained in either run. The query patch does not have a demonstrated idle-memory effect. Dev already meets 137 KiB after a quiet minute, so keep that budget and measure it after the pool has closed its quiet connections. The default 10-second run can remain useful as a separate sample near the cleanup boundary.

The traced process on both current builds had 52 KiB dirty at readiness, 80 right after the two requests, and 40 after quiet. At the final point, both had 16 KiB of stack, 8 KiB of writable ELF and BSS, 8 KiB of anonymous allocator mappings, 4 KiB in the brk heap, and a 4 KiB TLS page. The trace measures a single process, whereas the cgroup average includes other members and address layouts.

The current builds also returned zero allocations each for 4,000 successful warmed single-note and list reads. The interleaved throughput runs reported the following ranges with no errors on the three measured endpoints.

| Current throughput check | Dev rps | Query candidate rps | Floor |
| --- | ---: | ---: | ---: |
| Health | 48,004–50,180 | 38,419–53,651 | 180,000 |
| Single note | 17,628–18,960 | 18,165–18,519 | 75,000 |
| List | 8,724–11,170 | 10,349–11,049 | 43,000 |

Every range missed its floor. One-minute load was 108–118 around these runs. This leaves throughput qualification open even though the read ranges overlap.

For full Notes, budget 0.55 MB on the current dev build. A 0.53 MB budget would fit the query candidate once it passes the unchanged throughput floors on a quiet machine. The old 0.45 MB milestone predates the MCP integration and later input, response and cancellation checks. Keep the 137 KiB idle aim and define its measurement as a quiet minute. No limit in AGENTS.md was changed here.

## Validation and reproduction

The [current raw qualification](bench/20261226T181956Z-bc80d5d-v03-dev-qualification.txt) contains the new linker map summaries, density and dirty mappings, allocation counts, all four speed samples, and the complete torture output. `cargo t --workspace --all-features` passed all 223 cases in the [workspace run](bench/20261226T182401Z-89542d5-v03-dev-workspace-tests.txt). The full torture suite passed, including the file and OAuth sub-suites. An earlier outer timeout was too short for the file suite's intentional two-minute wait. The final outer timeout allowed the suite to finish and changed none of its checks. The patch is available as `5e99c0c` and the tested merge as `bc80d5d`. Keep the candidate separate from the release until the throughput floors are verified. No aarch64 run was performed for this patch.

Set `MOTE_DB` to a dedicated seeded benchmark database, `MOTE_PORT` to a free port, and `CARGO_BUILD_JOBS=8`. Use a separate test database for `cargo t`. With the built artifact copied to `bench/out/notes`, these are the measurement commands.

```sh
MOTE_SIZE_COUNTS=303a13b,bc80d5d flock -o ~/.cache/mote-bench.lock bash bench/size-history.sh 303a13b bc80d5d
flock -o ~/.cache/mote-bench.lock bash bench/size-compare.sh 303a13b bc80d5d
MOTE_DENSITY_DETAILS=1 MOTE_DENSITY_TIMELINE=1 MOTE_DENSITY_IDLE_SECONDS=60 flock -o ~/.cache/mote-bench.lock bash bench/density.sh 40 9610
MOTE_IDLE_SECONDS=60 flock -o ~/.cache/mote-bench.lock python3 bench/idle-layout.py bench/out/notes
ulimit -Sn 4096
PYTHONUNBUFFERED=1 flock -o ~/.cache/mote-bench.lock timeout 340s python3 bench/torture.py
```
